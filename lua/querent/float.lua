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
  height = math.min(height, math.floor(vim.o.lines * 0.8))
  local footer = options.footer or 'q closes'
  width = math.max(width, util.width(options.title or '') + 4, util.width(footer) + 4)
  local buffer = vim.api.nvim_create_buf(false, true)
  vim.bo[buffer].bufhidden = 'wipe'
  vim.api.nvim_buf_set_lines(buffer, 0, -1, false, lines)
  vim.bo[buffer].modifiable = false
  -- Not the filetype, which would start language servers and other plugins.
  vim.bo[buffer].syntax = options.syntax or ''
  M.highlight(buffer, options.marks or {})
  local place = M.place(width, height, { title = options.title, footer = footer })
  local window = vim.api.nvim_open_win(buffer, true, place)
  util.plain_window(window, { wrap = true, linebreak = options.syntax == nil, cursorline = false })
  for _, key in ipairs({ 'q', '<Esc>' }) do
    vim.keymap.set('n', key, function()
      pcall(vim.api.nvim_win_close, window, true)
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

--- What somebody has typed ahead must not answer a question that they haven't seen.
local TYPED_AHEAD = 300 * 1000000

--- Asks a question. Each choice has a `key`, a `text` and what `done` gets for it. Everything
--- that closes the window without a choice, `Enter` included, calls `done` with nothing.
---
--- - `title`, `lines`, `marks`, `syntax`: what the question is about
--- - `no`: what `Enter` does, in words
--- - `danger`: draw the border in the color of errors
function M.ask(options, done)
  local lines = vim.list_extend({}, options.lines)
  local list = vim.deepcopy(options.marks or {})
  table.insert(lines, '')
  local choices = vim.list_extend({}, options.choices)
  table.insert(choices, { key = 'Enter', text = options.no })
  for _, choice in ipairs(choices) do
    table.insert(lines, (' %-6s %s'):format(choice.key, choice.text))
    list[#lines] = { { 1, 1 + #choice.key, 'QuerentKey' } }
  end
  local before = vim.api.nvim_get_current_win()
  local mode = vim.api.nvim_get_mode().mode
  if vim.startswith(mode, 'no') then
    -- The first half of a command, such as the `y` of `yy`, would swallow the first answer. The
    -- question itself doesn't hear this key, because it comes too early.
    vim.api.nvim_input('<Esc>')
  elseif mode ~= 'n' then
    vim.cmd.stopinsert()
  end
  local window, buffer = M.show({
    title = options.title,
    lines = lines,
    marks = list,
    syntax = options.syntax,
    footer = 'Press one of these keys',
  })
  if options.danger then
    vim.wo[window].winhighlight = 'FloatBorder:QuerentProductionName,FloatTitle:QuerentProduction'
  end
  local opened = vim.uv.hrtime()
  local answered = false
  local function answer(value)
    if answered then
      return
    end
    answered = true
    pcall(vim.api.nvim_win_close, window, true)
    if vim.api.nvim_win_is_valid(before) then
      vim.api.nvim_set_current_win(before)
    end
    done(value)
  end
  for _, choice in ipairs(options.choices) do
    vim.keymap.set('n', choice.key, function()
      if vim.uv.hrtime() - opened > TYPED_AHEAD then
        answer(choice.value)
      end
    end, { buffer = buffer, nowait = true, desc = choice.text })
  end
  for _, key in ipairs({ '<CR>', '<Esc>', 'q', '<C-c>' }) do
    vim.keymap.set('n', key, function()
      if vim.uv.hrtime() - opened > TYPED_AHEAD then
        answer(nil)
      end
    end, { buffer = buffer, nowait = true, desc = options.no })
  end
  vim.api.nvim_create_autocmd('BufWipeout', {
    buffer = buffer,
    once = true,
    callback = vim.schedule_wrap(function()
      answer(nil)
    end),
  })
end

return M
