--- Windows in the middle of the screen: to read something, and to answer a question.
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.float')

local function border()
  local wanted = vim.o.winborder
  return wanted ~= '' and wanted or 'rounded'
end

--- Where a window of this size goes. With `title` and `footer` in its border.
function M.place(width, height, options)
  options = options or {}
  local columns, lines = vim.o.columns, vim.o.lines - vim.o.cmdheight - 1
  width = math.max(20, math.min(width, columns - 4))
  height = math.max(1, math.min(height, lines - 3))
  return {
    relative = 'editor',
    width = width,
    height = height,
    row = math.max(0, math.floor((lines - height - 2) / 2)),
    col = math.max(0, math.floor((columns - width - 2) / 2)),
    style = 'minimal',
    border = border(),
    title = options.title and (' %s '):format(util.shorten(options.title, width - 4)) or nil,
    title_pos = options.title and 'left' or nil,
    footer = options.footer and (' %s '):format(util.shorten(options.footer, width - 4)) or nil,
    footer_pos = options.footer and 'left' or nil,
  }
end

--- Highlights parts of lines. `list[line]` holds the first byte, the last one and the group.
function M.highlight(buffer, list)
  for line, parts in pairs(list) do
    for _, part in ipairs(parts) do
      vim.api.nvim_buf_set_extmark(buffer, marks, line - 1, part[1], {
        end_col = part[2],
        hl_group = part[3],
      })
    end
  end
end

--- Shows lines to read. `q` and `Esc` close it.
---
--- - `title`, `lines`, `footer`
--- - `marks`: see `M.highlight`
--- - `scrolls`: the footer for when not all lines fit
--- - `syntax`: of the text
--- - `wide`: use most of the screen instead of only what the lines need
function M.show(options)
  local lines = options.lines
  local width = 0
  for index = 1, math.min(#lines, 1000) do
    width = math.max(width, util.width(lines[index]))
  end
  local most = math.floor(vim.o.columns * 0.9)
  width = math.min(width + 1, most)
  local height = 0
  for index = 1, math.min(#lines, 1000) do
    height = height + math.max(1, math.ceil(util.width(lines[index]) / width))
  end
  local most_lines = math.max(1, vim.o.lines - vim.o.cmdheight - 4)
  local is_long = height > most_lines
  height = math.min(height, most_lines)
  local footer = is_long and options.scrolls or options.footer or 'q closes'
  width = math.max(width, util.width(options.title or '') + 4, util.width(footer) + 4)
  local buffer = vim.api.nvim_create_buf(false, true)
  vim.bo[buffer].bufhidden = 'wipe'
  vim.api.nvim_buf_set_lines(buffer, 0, -1, false, lines)
  vim.bo[buffer].modifiable = false
  -- Not the filetype, which would start language servers and other plugins.
  vim.bo[buffer].syntax = options.syntax or ''
  M.highlight(buffer, options.marks or {})
  local place = M.place(width, height, { title = options.title, footer = footer })
  -- Also over the window of a value.
  place.zindex = 65
  local window = vim.api.nvim_open_win(buffer, true, place)
  util.plain_window(window, { wrap = true, linebreak = options.syntax == nil, cursorline = false })
  vim.wo[window].winhighlight = util.FLOAT
  for _, key in ipairs({ 'q', '<Esc>' }) do
    vim.keymap.set('n', key, function()
      pcall(vim.api.nvim_win_close, window, true)
      util.swallow_q()
    end, { buffer = buffer, nowait = true, desc = 'Close' })
  end
  vim.api.nvim_create_autocmd('WinLeave', {
    buffer = buffer,
    once = true,
    callback = vim.schedule_wrap(function()
      pcall(vim.api.nvim_win_close, window, true)
    end),
  })
  return window, buffer
end

--- What somebody types without having read a question must not answer it. So a key counts only
--- when none came for this long, in nanoseconds.
local QUIET = 300 * 1000000

--- Asks a question. Each choice has a `key`, a `text` and what `done` gets for it. Everything
--- that closes the window without a choice, `Enter`, `n` and `q` included, calls `done` with
--- nothing. A click on a choice takes it.
---
--- - `title`, `lines`, `marks`: what the question is about. If it is long, it scrolls above the
---   choices, which are always there
--- - `no`: what `Enter` does, in words
--- - `danger`: draw the border in the color of errors
function M.ask(options, done)
  local before = vim.api.nvim_get_current_win()
  local mode = vim.api.nvim_get_mode().mode
  if vim.startswith(mode, 'no') then
    -- The first half of a command, such as the `y` of `yy`, would swallow the first answer. The
    -- question itself doesn't hear this key, because it comes too early.
    vim.api.nvim_input('<Esc>')
  elseif mode ~= 'n' then
    vim.cmd.stopinsert()
  end

  local choices = vim.list_extend({}, options.choices)
  local no = { key = 'Enter', text = options.no }
  table.insert(choices, no)
  local below, below_marks = {}, {}
  for index, choice in ipairs(choices) do
    below[index] = (' %-6s %s'):format(choice.key, choice.text)
    below_marks[index] = { { 1, 1 + #choice.key, 'QuerentKey' } }
  end
  local footer = 'Press one of these keys'
  local width = math.max(util.width(options.title) + 4, #footer + 4)
  for _, line in ipairs(vim.list_extend(vim.list_extend({}, options.lines), below)) do
    width = math.max(width, util.width(line) + 1)
  end
  width = math.min(width, math.floor(vim.o.columns * 0.9))
  local height = 0
  for _, line in ipairs(options.lines) do
    height = height + math.max(1, math.ceil(util.width(line) / width))
  end
  local room = vim.o.lines - vim.o.cmdheight - 6 - #below
  local is_long = height > room
  if is_long then
    height = math.max(2, room)
    footer = 'j and k scroll. ' .. footer
    width = math.max(width, #footer + 4)
  end

  -- The frame has the choices at its bottom, and the question is a window over the rest of it.
  local frame, text = vim.api.nvim_create_buf(false, true), vim.api.nvim_create_buf(false, true)
  local blank = {}
  for index = 1, height + 1 do
    blank[index] = ''
  end
  if is_long then
    blank[height + 1] = ('─'):rep(width)
  end
  vim.api.nvim_buf_set_lines(frame, 0, -1, false, vim.list_extend(blank, below))
  vim.api.nvim_buf_set_lines(text, 0, -1, false, options.lines)
  local shifted = {}
  for index, parts in ipairs(below_marks) do
    shifted[height + 1 + index] = parts
  end
  M.highlight(frame, shifted)
  M.highlight(text, options.marks or {})
  for _, buffer in ipairs({ frame, text }) do
    vim.bo[buffer].bufhidden = 'wipe'
    vim.bo[buffer].modifiable = false
  end
  local place = M.place(width, height + 1 + #below, { title = options.title, footer = footer })
  place.zindex = 70
  local outer = vim.api.nvim_open_win(frame, false, place)
  util.plain_window(outer, { cursorline = false })
  local window = vim.api.nvim_open_win(text, true, {
    relative = 'win',
    win = outer,
    row = 0,
    col = 0,
    width = place.width,
    height = math.min(height, place.height),
    style = 'minimal',
    border = 'none',
    zindex = 71,
  })
  util.plain_window(window, { wrap = true, linebreak = true, breakindent = true, cursorline = false })
  vim.wo[window].winhighlight = util.FLOAT
  vim.wo[outer].winhighlight = options.danger
      and 'NormalFloat:QuerentFloat,FloatBorder:QuerentProductionName,FloatTitle:QuerentProduction,FloatFooter:QuerentFloatTitle'
    or util.FLOAT

  -- Each key begins the time again, also one that means nothing here.
  local typed_at = vim.uv.hrtime()
  local previous = typed_at
  local watching = vim.api.nvim_create_namespace('')
  vim.on_key(function(_, key)
    if key ~= '' then
      previous, typed_at = typed_at, vim.uv.hrtime()
    end
  end, watching)
  local answered = false
  local function answer(value)
    if answered then
      return
    end
    answered = true
    vim.on_key(nil, watching)
    pcall(vim.api.nvim_win_close, window, true)
    pcall(vim.api.nvim_win_close, outer, true)
    if vim.api.nvim_win_is_valid(before) then
      vim.api.nvim_set_current_win(before)
    end
    done(value)
  end
  local function key(name, work)
    vim.keymap.set('n', name, function()
      if typed_at - previous > QUIET then
        work()
      end
    end, { buffer = text, nowait = true })
  end
  -- Letters that change text have nothing to do here.
  for letter in ('aAcCdDiIoOpPrRsSuUxXyY.'):gmatch('.') do
    vim.keymap.set('n', letter, '<Nop>', { buffer = text, nowait = true })
  end
  for _, name in ipairs({ '<CR>', '<Esc>', 'q', 'n', '<C-c>' }) do
    key(name, function()
      answer(nil)
    end)
  end
  for _, choice in ipairs(options.choices) do
    key(choice.key, function()
      answer(choice.value)
    end)
  end
  -- The answer comes when the button is up. Otherwise that would move the cursor in the window behind.
  local pressed
  local function under_mouse()
    local mouse = vim.fn.getmousepos()
    return mouse.winid == outer and choices[mouse.line - height - 1] or nil
  end
  vim.keymap.set('n', '<LeftMouse>', function()
    pressed = typed_at - previous > QUIET and under_mouse() or nil
  end, { buffer = text, nowait = true })
  vim.keymap.set('n', '<LeftRelease>', function()
    if pressed and pressed == under_mouse() then
      answer(pressed.value)
    end
  end, { buffer = text, nowait = true })
  vim.api.nvim_create_autocmd('BufWipeout', {
    buffer = text,
    once = true,
    callback = vim.schedule_wrap(function()
      answer(nil)
    end),
  })
  vim.api.nvim_create_autocmd('WinLeave', {
    buffer = text,
    once = true,
    callback = vim.schedule_wrap(function()
      answer(nil)
    end),
  })
end

return M
