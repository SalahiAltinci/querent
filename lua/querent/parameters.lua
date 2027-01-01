--- Asks for the values of parameters such as `:id`, all of them in one window, before a statement
--- runs. The engine writes them into the statement, and the window shows it as it will run.
local async = require('querent.async')
local client = require('querent.client')
local connections = require('querent.connections')
local float = require('querent.float')
local picker = require('querent.picker')
local typing = require('querent.typing')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.parameters')

--- What was typed last, by connection and parameter. The history has it too, unless it is off or the
--- statement isn't kept, and this begins with that.
local last = {}

--- How long Enter does nothing, in nanoseconds. Whoever presses it twice hasn't read anything yet.
local QUIET = 300 * 1000000

local HELP = 'Text gets its quotes by itself. 42, null and true stay as they are, =now() is an expression.'

--- One field for each parameter, and for each statement which fields its parameters are. The same
--- name in several statements is one field, but every `?` and `$1` is another one.
local function fields_of(statements, connection)
  local fields, by_name, uses = {}, {}, {}
  last[connection] = last[connection] or require('querent.history').values(connection)
  local known = last[connection]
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
        field = { label = label, key = key, statement = number, typed = '', suggestion = known[key], list = parameter.list }
        table.insert(fields, field)
        field.number = #fields
        -- Without a name it is known by its place, in the history too.
        field.place = not parameter.shared and index or nil
        by_name[key] = parameter.shared and field or nil
      end
      table.insert(uses[number], field)
    end
  end
  return fields, uses
end

--- What a field stands for: what is typed, or the suggestion as long as nothing is. Blanks alone are
--- no value: the suggestion isn't on the screen then, and nobody may run what they don't see.
local function value_of(field)
  if field.typed == '' then
    return field.suggestion
  end
  return field.typed:find('%S') and field.typed or nil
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

--- What helps with this very value, or nothing.
local function hint_for(field, connection)
  local value = value_of(field) or ''
  local rules = connections.rules(connection)
  if field.list and not value:find('^%s*=') then
    return value:find(',') and 'This is one text. =\'SE\', \'TR\' are two values, and =1, 2 two numbers.'
      or 'Several values: =\'SE\', \'TR\' or =1, 2'
  elseif rules and rules.kind == 'oracle' and value:find('^%s*%d%d%d%d%-%d%d%-%d%d') then
    local day, time = value:match('^%s*(%d+%-%d+%-%d+)'), value:match('%d%d:%d%d:?%d*%.?%d*')
    return time and ('For Oracle this is a text. =timestamp \'%s %s\' is a time.'):format(day, #time == 5 and time .. ':00' or time)
      or ('For Oracle this is a text. =date \'%s\' is a date.'):format(day)
  end
end

-- Pastes

--- What pastes into the window that is open, and the buffer in which one types there.
local open_input, put_in

local paste, pasted = vim.paste, {}
vim.paste = function(lines, phase)
  if not open_input or vim.api.nvim_get_current_buf() ~= open_input then
    return paste(lines, phase)
  end
  if util.swallows_paste() then
    -- It was meant for the file, like the keys at this moment.
    return true
  end
  if phase < 2 then
    pasted = { '' }
  end
  -- The first line of a part goes on with the last one of the part before.
  pasted[#pasted] = pasted[#pasted] .. (lines[1] or '')
  vim.list_extend(pasted, lines, 2)
  if phase == -1 or phase == 3 then
    put_in(table.concat(pasted, '\n'))
  end
  return true
end

--- Opens the window. Calls `done` with the answer of the engine, or with nothing. `does` is what comes
--- after it: `runs`, for example.
local function open(connection, statements, fields, uses, does, done)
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
  local title = (production and 'PRODUCTION: ' or '') .. 'Values for ' .. connection
  local at_once = require('querent.keys').first('sql', 'run_typing') or 'Ctrl-Enter'
  local config = float.place(width, count + #help + 2 + below, {
    title = title,
    footer = #fields > 1 and ('Enter goes on and then %s it, %s %s it now, Esc leaves'):format(does, at_once, does)
      or ('Enter %s it, Esc leaves'):format(does),
  })
  width = config.width
  local before = typing.remember()
  local was_typing = before.was_typing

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
  vim.wo[windows[2]].linebreak = true
  -- The line for typing has one line, so a line break in a value is a zero byte there, which no value
  -- can have.
  vim.wo[windows[3]].conceallevel = 2
  vim.wo[windows[3]].concealcursor = 'nivc'
  vim.fn.matchadd('Conceal', '\\%x00', 10, -1, { conceal = '↵', window = windows[3] })
  if production then
    vim.wo[windows[1]].winhighlight =
      'NormalFloat:QuerentFloat,FloatBorder:QuerentProductionName,FloatTitle:QuerentProduction,FloatFooter:QuerentFloatTitle'
  end
  for _, buffer in ipairs({ frame, preview, input }) do
    vim.bo[buffer].bufhidden = 'wipe'
  end
  vim.bo[preview].syntax = 'sql'
  picker.no_completion(input)

  local current, first = fields[1], 1
  local opened = vim.uv.hrtime()
  --- Keys were lost that came before anybody can have read this.
  local has_dropped = false
  --- What is wrong with a value, by field: what the last preview said, and why Enter didn't run it.
  --- A preview can come after that, and must not take it away.
  local problems, refused = {}, {}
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
    local problem = refused[current] or problems[current]
    local special = problem
      or has_dropped and 'What you typed came too early and isn\'t taken, neither here nor in the file.'
      or hint_for(current, connection)
    for index = 1, #help do
      local text = special and (index == 1 and util.shorten(special, width - 2) or '') or help[index]
      lines[count + 1 + index] = ' ' .. text
      local group = problem and 'QuerentError' or special and 'QuerentWarning' or 'QuerentDim'
      highlights[count + 1 + index] = { { 1, 1 + #text, group } }
    end
    if #fields > count then
      -- Not all fit, and nobody would know.
      local text = (' %s, %d of %d '):format(title, current.number, #fields)
      vim.api.nvim_win_set_config(windows[1], { title = text, title_pos = 'left' })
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

  local function write_input(text)
    local line = text:gsub('\n', '\0')
    vim.api.nvim_buf_set_lines(input, 0, -1, false, { line })
    vim.api.nvim_win_set_cursor(windows[3], { 1, #line })
  end

  --- Neovim tells about typed text only when no more keys wait, so every key looks first.
  local function read()
    local lines = vim.api.nvim_buf_get_lines(input, 0, -1, false)
    local text = table.concat(lines, '\n')
    if #lines > 1 then
      -- From a register.
      text = util.without_last_break(text)
      write_input(text)
    end
    text = text:gsub('%z', '\n')
    if text ~= current.typed then
      current.typed, has_dropped = text, false
      return true
    end
  end

  local function finish(answer)
    if finished then
      return
    end
    finished = true
    open_input = nil
    for index = 3, 1, -1 do
      pcall(vim.api.nvim_win_close, windows[index], true)
    end
    -- Not before insert mode is over, which takes a message away that is there by then.
    typing.back(before, function()
      done(answer)
    end)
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
    refused = {}
    for _, field in ipairs(fields) do
      if not value_of(field) then
        refused[field] = 'This one has no value yet. \'\' is an empty text, and null is none.'
        if field == current then
          draw()
        else
          go_to(field)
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
    local all, sent = {}, {}
    for number, statement in ipairs(statements) do
      all[number] = to_send(statement, uses[number])
    end
    for _, field in ipairs(fields) do
      sent[field] = field.typed
    end
    client.send('querent/fill', { connection = connection, statements = all }, {}, function(answer, err)
      sending = false
      if finished then
        return
      elseif not answer then
        refused[current] = client.describe(err)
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
          refused[field] = util.sentence(problem.message)
          draw()
          return
        end
      end
      -- What somebody has typed on meanwhile hasn't run.
      for field, typed in pairs(sent) do
        field.typed = typed
      end
      finish(answer)
    end)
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
  --- For keys that go on. What somebody types is taken from the start, but not these.
  local function when_seen(work)
    return function()
      if vim.uv.hrtime() - opened > QUIET then
        work()
      end
    end
  end
  map({ '<Tab>', '<Down>', '<C-n>' }, when_seen(step(1)))
  map({ '<S-Tab>', '<Up>', '<C-p>' }, when_seen(step(-1)))
  map({ '<CR>' }, when_seen(function()
    if current.number < #fields then
      step(1)()
    else
      run()
    end
  end))
  map({ '<C-CR>', '<D-CR>', '<C-j>' }, when_seen(run))
  map({ '<LeftMouse>', '<2-LeftMouse>' }, function()
    local mouse = vim.fn.getmousepos()
    local field = mouse.winid == windows[1] and mouse.line <= count and fields[first + mouse.line - 1]
    if field and field ~= current then
      go_to(field)
    elseif mouse.winid == windows[3] then
      vim.api.nvim_win_set_cursor(windows[3], { vim.fn.line('.'), math.max(0, mouse.column - 1) })
    end
  end)
  -- A click anywhere else would leave the window, and what is typed next would go into the file.
  map({ '<LeftRelease>', '<2-LeftRelease>', '<LeftDrag>', '<RightMouse>', '<MiddleMouse>' }, function() end)
  for _, key in ipairs({ '<Right>', '<End>' }) do
    map({ key }, function()
      read()
      if current.typed == '' and current.suggestion then
        write_input(current.suggestion)
        read()
        draw()
      else
        vim.api.nvim_feedkeys(vim.keycode(key), 'ni', false)
      end
    end)
  end
  map({ '<C-u>' }, function()
    write_input('')
    if read() then
      draw()
      draw_preview()
    end
  end)
  map({ '<Esc>', '<C-c>' }, function()
    finish(nil)
  end)
  open_input = input
  put_in = function(text)
    -- Whoever copies a whole line doesn't mean the break at its end.
    local line = util.without_last_break(text):gsub('\r?\n', '\0')
    local column = vim.api.nvim_win_get_cursor(windows[3])[2]
    vim.api.nvim_buf_set_text(input, 0, column, 0, column, { line })
    vim.api.nvim_win_set_cursor(windows[3], { 1, column + #line })
    if not vim.startswith(vim.api.nvim_get_mode().mode, 'i') then
      vim.cmd.startinsert({ bang = true })
    end
    if read() then
      draw()
      draw_preview()
    end
  end
  vim.api.nvim_create_autocmd({ 'TextChangedI', 'TextChanged' }, {
    buffer = input,
    callback = function()
      if read() then
        refused[current] = nil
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
  if was_typing then
    -- Whoever was typing SQL and types on means the file.
    util.swallow(function()
      if not finished and not has_dropped then
        has_dropped = true
        draw()
      end
    end)
  end
end

--- A value where it stands behind its name: the `=` of an expression would be a second one.
function M.shown(typed)
  return (typed:gsub('^%s*=%s*', ''))
end

--- `:id = 43, :status = open`
local function as_text(values)
  local parts = {}
  for _, its in ipairs(values) do
    table.insert(parts, ('%s = %s'):format(its.label, util.shorten(util.one_line(M.shown(its.typed)), 20)))
  end
  return util.shorten(table.concat(parts, ', '), 60)
end

--- Asks for the values of all parameters in some statements of an order. Returns the finished
--- statements, or nothing and why not. Has to be called with `async.go`.
---
--- A finished statement has its `text` and all that the engine says about it, the `range` of the
--- original in the file, that one as `source`, and the `places` of the values. `values` has what was
--- typed, and `with` the same as a text for the screen.
---
--- `on_open` is called when the window is there.
function M.fill(order, statements, on_open, does)
  local fields, uses = fields_of(statements, order.connection)
  if #fields == 0 then
    return statements
  end
  local answer = async.wait(function(done)
    open(order.connection, statements, fields, uses, does or 'runs', done)
    on_open()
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
    statement.needsEscapes = filled.needsEscapes
    if #uses[number] > 0 then
      statement.source, statement.places = statements[number].text, filled.places
    end
    if #uses[number] > 0 and not statement.secret then
      statement.values = {}
      for index, field in ipairs(uses[number]) do
        statement.values[index] =
          { label = (field.label:gsub(' in statement.*', '')), key = not field.place and field.key or nil, place = field.place, typed = value_of(field) }
      end
      statement.with = as_text(statement.values)
    end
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

--- Forgets the values of a connection, with its history.
function M.forget(connection)
  last[connection] = {}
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
