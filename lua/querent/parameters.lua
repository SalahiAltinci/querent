--- Asks for the values of parameters such as `:id`, all of them in one window, before a statement
--- runs. The engine writes them into the statement, and the window shows it as it will run.
local async = require('querent.async')
local client = require('querent.client')
local connections = require('querent.connections')
local float = require('querent.float')
local picker = require('querent.picker')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.parameters')

--- What was typed last, by connection and parameter. Only here and never in a file, because it can
--- be anything.
local last = {}

--- How long the window is there before Enter counts, in nanoseconds. Whoever presses it twice
--- hasn't read anything yet.
local QUIET = 300 * 1000000

local HELP = 'Text gets its quotes by itself. 42, null and true stay as they are, =now() is an expression.'

--- One field for each parameter, and for each statement which fields its parameters are. The same
--- name in several statements is one field, but every `?` and `$1` is another one.
local function fields_of(statements, connection)
  local fields, by_name, uses = {}, {}, {}
  local known = last[connection] or {}
  for number, statement in ipairs(statements) do
    uses[number] = {}
    local questions = 0
    for _, parameter in ipairs(statement.parameters or {}) do
      questions = questions + (parameter.name == '?' and 1 or 0)
    end
    local mark = 0
    for index, parameter in ipairs(statement.parameters or {}) do
      local key = parameter.shared and parameter.name or statement.text .. '\0' .. index
      local field = parameter.shared and by_name[key]
      if not field then
        local label = parameter.name
        if label == '?' and questions > 1 then
          mark = mark + 1
          label = '? ' .. mark
        end
        if not parameter.shared and #statements > 1 then
          label = ('%s in statement %d'):format(label, number)
        end
        field = { label = label, key = key, statement = number, typed = '', suggestion = known[key] }
        table.insert(fields, field)
        field.number = #fields
        by_name[key] = parameter.shared and field or nil
      end
      table.insert(uses[number], field)
    end
  end
  return fields, uses
end

--- What a field stands for: what is typed, or the suggestion as long as nothing is.
local function value_of(field)
  return field.typed:find('%S') and field.typed or field.suggestion
end

local function to_send(statement, fields)
  local values = {}
  for index, field in ipairs(fields) do
    values[index] = value_of(field) or vim.NIL
  end
  return { text = statement.text, values = values }
end

--- Where a character of a text is: line and byte, from 0.
local function place(text, character)
  local before = text:sub(1, vim.str_byteindex(text, 'utf-32', character, false))
  local _, line = before:gsub('\n', '')
  return line, #before:match('[^\n]*$')
end

--- Opens the window. Calls `done` with the answer of the engine, or with nothing.
local function open(connection, statements, fields, uses, done)
  local production = connections.is_production(connection)
  local widest = 0
  for _, field in ipairs(fields) do
    widest = math.max(widest, util.width(field.label))
  end
  local width = math.min(96, vim.o.columns - 6)
  widest = math.min(widest, math.floor(width / 2))
  local help = util.wrap(HELP, width - 2)
  local room = vim.o.lines - vim.o.cmdheight - 5
  local longest = 0
  for _, statement in ipairs(statements) do
    if #(statement.parameters or {}) > 0 then
      local _, breaks = statement.text:gsub('\n', '')
      longest = math.max(longest, breaks + 1 + math.floor(#statement.text / width))
    end
  end
  -- The fields scroll when there are many, and so does the statement.
  local count = math.min(#fields, math.max(1, math.floor((room - #help) / 2)))
  local below = math.max(1, math.min(longest + 1, room - count - #help - 2, 16))
  local config = float.place(width, count + #help + 2 + below, {
    title = (production and 'PRODUCTION: ' or '') .. 'Values for ' .. connection,
    footer = #fields > 1 and 'Enter goes to the next one and then runs it, Esc leaves'
      or 'Enter runs it, Esc leaves',
  })
  width = config.width
  local before = vim.api.nvim_get_current_win()
  local was_typing = vim.startswith(vim.api.nvim_get_mode().mode, 'i')

  local frame, preview, input =
    vim.api.nvim_create_buf(false, true), vim.api.nvim_create_buf(false, true), vim.api.nvim_create_buf(false, true)
  local windows = { vim.api.nvim_open_win(frame, false, config) }
  local inside = { relative = 'win', win = windows[1], style = 'minimal', border = 'none', zindex = 60 }
  windows[2] = vim.api.nvim_open_win(
    preview,
    false,
    vim.tbl_extend('error', inside, { row = count + #help + 2, col = 1, width = width - 1, height = below })
  )
  local left = widest + 3
  local function input_at(row)
    return vim.tbl_extend('error', inside, { row = row, col = left, width = width - left, height = 1 })
  end
  windows[3] = vim.api.nvim_open_win(input, true, input_at(0))
  for _, window in ipairs(windows) do
    vim.wo[window].winhighlight = util.FLOAT
    vim.wo[window].wrap = window == windows[2]
  end
  vim.wo[windows[2]].breakindent = true
  if production then
    vim.wo[windows[1]].winhighlight =
      'NormalFloat:QuerentFloat,FloatBorder:QuerentProductionName,FloatTitle:QuerentProduction,FloatFooter:QuerentFloatTitle'
  end
  for _, buffer in ipairs({ frame, preview, input }) do
    vim.bo[buffer].bufhidden = 'wipe'
  end
  vim.bo[preview].syntax = 'sql'
  picker.no_completion(input)

  local opened = vim.uv.hrtime()
  local current, first = fields[1], 1
  --- What is wrong with a value, by field.
  local problems = {}
  local finished, sending = false, false

  local function draw()
    first = math.max(math.min(first, current.number), current.number - count + 1)
    local lines, highlights = { '' }, {}
    for index = first, first + count - 1 do
      local field = fields[index]
      local label = util.shorten(field.label, widest)
      local text = ' ' .. label .. (' '):rep(widest - util.width(label) + 2)
      local group = field == current and 'QuerentKey' or 'QuerentDim'
      highlights[index - first + 1] = { { 1, 1 + #label, group } }
      if field ~= current then
        local value = value_of(field)
        local shown = util.shorten(util.one_line(value or ''), width - left - 1)
        table.insert(highlights[index - first + 1], { #text, #text + #shown, field.typed == '' and 'QuerentDim' or 'QuerentInfo' })
        text = text .. shown
      end
      lines[index - first + 1] = text
    end
    local problem = problems[current]
    for index = 1, #help do
      local text = problem and (index == 1 and util.shorten(problem, width - 2) or '') or help[index]
      lines[count + 1 + index] = ' ' .. text
      highlights[count + 1 + index] = { { 1, 1 + #text, problem and 'QuerentError' or 'QuerentDim' } }
    end
    lines[count + 1] = ''
    lines[count + #help + 2] = ('─'):rep(width)
    vim.api.nvim_buf_clear_namespace(frame, -1, 0, -1)
    vim.api.nvim_buf_set_lines(frame, 0, -1, false, lines)
    float.highlight(frame, highlights)
    -- What Enter takes when nothing is typed.
    vim.api.nvim_buf_clear_namespace(input, marks, 0, -1)
    if current.typed == '' then
      vim.api.nvim_buf_set_extmark(input, marks, 0, 0, {
        virt_text = { { current.suggestion and util.one_line(current.suggestion) .. '   as last time, Right edits it' or '', 'QuerentDim' } },
        virt_text_pos = 'overlay',
      })
    end
  end

  local asked = 0
  --- Shows the statement as it would run now.
  local function draw_preview()
    asked = asked + 1
    local mine, number = asked, current.statement
    client.send('querent/fill', {
      connection = connection,
      statements = { to_send(statements[number], uses[number]) },
    }, {}, function(answer)
      if finished or mine ~= asked or not answer then
        return
      end
      local filled = answer.statements[1]
      local text = filled.statement.text
      vim.api.nvim_buf_set_lines(preview, 0, -1, false, vim.split(text, '\n'))
      vim.api.nvim_buf_clear_namespace(preview, marks, 0, -1)
      local seen = false
      for _, its in ipairs(filled.places) do
        local is_current = uses[number][its.parameter + 1] == current
        local line, column = place(text, its.start)
        local last_line, last_column = place(text, its['end'])
        vim.api.nvim_buf_set_extmark(preview, marks, line, column, {
          end_row = last_line,
          end_col = last_column,
          hl_group = is_current and 'QuerentRunning' or 'QuerentKey',
          priority = 300,
        })
        if is_current and not seen then
          seen = true
          vim.api.nvim_win_set_cursor(windows[2], { line + 1, column })
        end
      end
      for _, field in ipairs(uses[number]) do
        problems[field] = nil
      end
      for _, problem in ipairs(filled.problems) do
        problems[uses[number][problem.parameter + 1]] = util.sentence(problem.message)
      end
      draw()
    end)
  end

  --- Neovim tells about typed text only when no more keys wait, so every key looks first.
  local function read()
    local text = table.concat(vim.api.nvim_buf_get_lines(input, 0, -1, false), '\n')
    if text ~= current.typed then
      current.typed = text
      return true
    end
  end

  local function finish(answer)
    if finished then
      return
    end
    finished = true
    if not was_typing then
      vim.cmd.stopinsert()
    end
    for index = 3, 1, -1 do
      pcall(vim.api.nvim_win_close, windows[index], true)
    end
    if vim.api.nvim_win_is_valid(before) then
      vim.api.nvim_set_current_win(before)
    end
    -- Insert mode ends only after this.
    vim.schedule(function()
      done(answer)
    end)
  end

  local function write_input(text)
    local lines = vim.split(text, '\n')
    vim.api.nvim_buf_set_lines(input, 0, -1, false, lines)
    vim.api.nvim_win_set_cursor(windows[3], { #lines, #lines[#lines] })
  end

  local function go_to(field)
    read()
    current = field
    write_input(field.typed)
    draw()
    vim.api.nvim_win_set_config(windows[3], input_at(current.number - first))
    draw_preview()
  end

  local function run()
    read()
    for _, field in ipairs(fields) do
      if not value_of(field) then
        problems[field] = 'This one has no value yet. \'\' is an empty text, and null is none.'
        local problem = problems[field]
        if field == current then
          draw()
        else
          go_to(field)
          problems[field] = problem
          draw()
        end
        return
      end
    end
    if sending then
      return
    end
    sending = true
    -- The previews that are on their way would take away what is said now.
    asked = asked + 1
    local all = {}
    for number, statement in ipairs(statements) do
      all[number] = to_send(statement, uses[number])
    end
    client.send('querent/fill', { connection = connection, statements = all }, {}, function(answer, err)
      sending = false
      if finished then
        return
      elseif not answer then
        problems[current] = client.describe(err)
        draw()
        return
      end
      for number, filled in ipairs(answer.statements) do
        local problem = filled.problems[1]
        if problem then
          local field = uses[number][problem.parameter + 1]
          if field ~= current then
            go_to(field)
          end
          problems[field] = util.sentence(problem.message)
          draw()
          return
        end
      end
      finish(answer)
    end)
  end

  local function is_too_early()
    return vim.uv.hrtime() - opened < QUIET
  end
  local function map(keys, work)
    for _, key in ipairs(keys) do
      vim.keymap.set({ 'i', 'n' }, key, work, { buffer = input, nowait = true })
    end
  end
  local function step(by)
    return function()
      local field = fields[current.number + by]
      if field then
        go_to(field)
      end
    end
  end
  map({ '<Tab>', '<Down>', '<C-n>' }, step(1))
  map({ '<S-Tab>', '<Up>', '<C-p>' }, step(-1))
  map({ '<CR>' }, function()
    if is_too_early() then
      return
    elseif current.number < #fields then
      step(1)()
    else
      run()
    end
  end)
  map({ '<C-CR>', '<C-j>' }, function()
    if not is_too_early() then
      run()
    end
  end)
  for _, key in ipairs({ '<Right>', '<End>' }) do
    map({ key }, function()
      read()
      if current.typed == '' and current.suggestion then
        write_input(current.suggestion)
        read()
        draw()
      else
        vim.api.nvim_feedkeys(vim.keycode(key), 'n', false)
      end
    end)
  end
  map({ '<Esc>', '<C-c>' }, function()
    finish(nil)
  end)
  vim.api.nvim_create_autocmd({ 'TextChangedI', 'TextChanged' }, {
    buffer = input,
    callback = function()
      if read() then
        draw()
        draw_preview()
      end
    end,
  })
  vim.api.nvim_create_autocmd('BufLeave', {
    buffer = input,
    once = true,
    callback = vim.schedule_wrap(function()
      finish(nil)
    end),
  })
  draw()
  draw_preview()
  vim.cmd.startinsert()
end

--- Asks for the values of all parameters in some statements of an order. Returns the finished
--- statements, or nothing and why not. Has to be called with `async.go`.
---
--- A finished statement has its `text` and all that the engine says about it, the `range` of the
--- original in the file, that one as `source`, and the `places` of the values.
function M.fill(order, statements)
  local fields, uses = fields_of(statements, order.connection)
  if #fields == 0 then
    return statements
  end
  local answer = async.wait(function(done)
    open(order.connection, statements, fields, uses, done)
  end)
  if not answer then
    return nil, 'nothing was run'
  elseif answer.version ~= order.version then
    return nil, ('`%s` has just been changed, so nothing was run'):format(order.connection)
  end
  local finished, secret = {}, {}
  for number, filled in ipairs(answer.statements) do
    local statement = filled.statement
    statement.range = statements[number].range
    statement.source, statement.places = statements[number].text, filled.places
    finished[number] = statement
    for _, field in ipairs(uses[number]) do
      secret[field] = secret[field] or statement.secret
    end
  end
  local known = last[order.connection] or {}
  last[order.connection] = known
  for _, field in ipairs(fields) do
    known[field.key] = not secret[field] and value_of(field) or nil
  end
  return finished
end

--- Where a position in a finished statement was in the original. Both count characters from 0. A
--- position inside of a value is that of its parameter.
function M.source_position(statement, position)
  local shift = 0
  for _, its in ipairs(statement.places or {}) do
    if position < its.start then
      break
    elseif position < its['end'] then
      return its.sourceStart
    end
    shift = its.sourceEnd - its['end']
  end
  return position + shift
end

return M
