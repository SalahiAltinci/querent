--- A small window over a value of a result, in which it is changed as text. A value that has
--- several lines or doesn't fit there gets a larger window.
---
--- Nothing that somebody types gets lost: every way out of the window takes the value but
--- `Ctrl-C`, and `u` in the result takes it back.
local float = require('querent.float')
local util = require('querent.util')

local M = {}

local NAME = 'querent://value'

--- The window that is open. There is only one.
local open

--- Leaves the insert mode when the cursor is back in the table. That moves the cursor to the left,
--- there too, and maybe into another column. So it goes back to where it was.
function M.stop_typing(window)
  local cursor = vim.api.nvim_win_get_cursor(window)
  vim.api.nvim_create_autocmd('InsertLeave', {
    once = true,
    callback = function()
      if vim.api.nvim_win_is_valid(window) then
        pcall(vim.api.nvim_win_set_cursor, window, cursor)
      end
    end,
  })
  vim.cmd.stopinsert()
end

function M.is_typing()
  return vim.api.nvim_get_mode().mode:sub(1, 1) == 'i'
end

--- Whether a text belongs into the large window.
local function is_long(value, room)
  return value:find('\n', 1, true) ~= nil or util.width(value) > room
end

local function place_inline(options, width)
  local columns = vim.o.columns
  local place = vim.fn.screenpos(options.window, options.line, options.byte)
  local first = vim.fn.win_screenpos(options.window)
  local row = place.row > 0 and place.row or first[1]
  local column = place.col > 0 and place.col or first[2]
  width = math.min(math.max(width, options.width), columns - 2)
  return {
    relative = 'editor',
    row = row - 1,
    col = math.max(0, math.min(column - 1, columns - width - 1)),
    width = width,
    height = 1,
    style = 'minimal',
    border = 'none',
    zindex = 60,
  }
end

local WAYS_OUT = 'Esc, then Enter takes it. Ctrl-C leaves it as it was'

local function place_large(options, lines)
  local width, height = #WAYS_OUT + 4, 0
  for index = 1, math.min(#lines, 1000) do
    width = math.max(width, util.width(lines[index]) + 2)
  end
  width = math.min(width, math.floor(vim.o.columns * 0.9))
  for index = 1, math.min(#lines, 1000) do
    height = height + math.max(1, math.ceil(util.width(lines[index]) / width))
  end
  height = math.max(5, math.min(height + 1, math.floor(vim.o.lines * 0.8)))
  local place = float.place(math.max(width, util.width(options.title) + 4), height, {
    title = options.title,
    footer = WAYS_OUT,
  })
  place.zindex = 60
  return place
end

--- Opens the window at once, because whatever is typed next has to go there.
---
--- - `window`, `line`, `byte`, `width`: where the value is on the screen
--- - `value`: a text or `vim.NIL`, or nothing if it is still to come, see `fill`
--- - `title`: of the column
--- - `at_end`: where typing begins
--- - `large`: whatever the value is
--- - `is_document`: JSON that the database writes in its own way, so spaces and line breaks between
---   its parts mean nothing
--- - `done`: gets the new value, or nothing if it is the same, and what comes next: `write`, or by
---   how many columns to go on. Then Neovim may still be in insert mode
---
--- Returns an object with `fill(value)` and `close()`, which calls `done` with nothing.
function M.edit(options)
  if open then
    open.finish()
  end
  local buffer = vim.api.nvim_create_buf(false, true)
  local self = {}
  open = self
  -- So that `:w` works, which is what somebody who has changed a text presses.
  vim.bo[buffer].buftype = 'acwrite'
  vim.bo[buffer].bufhidden = 'wipe'
  pcall(vim.api.nvim_buf_set_name, buffer, ('%s/%d'):format(NAME, buffer))
  -- For plugins that complete words of a file.
  vim.b[buffer].completion = false
  local is_large = options.large or options.value == nil or (options.value ~= vim.NIL and is_long(options.value, vim.o.columns - 20))
  local lines = { '' }
  local window = vim.api.nvim_open_win(
    buffer,
    true,
    is_large and place_large(options, lines) or place_inline(options, 0)
  )
  util.plain_window(window, { wrap = is_large, linebreak = false, cursorline = false, list = false })
  vim.wo[window].winhighlight = is_large and util.FLOAT or 'NormalFloat:QuerentEditing'
  local null_mark = vim.api.nvim_create_namespace('querent.cell')
  local before, tick
  local is_null = false
  local over = false

  local function text()
    return table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, false), '\n')
  end

  --- What the user has made of it, or nothing if that is the same.
  local function new_value()
    if not before or vim.b[buffer].changedtick == tick then
      return nil
    end
    local now = text()
    -- Who has typed something into a null and has taken it out again wants an empty text.
    return (is_null or now ~= before) and now or nil
  end

  local function leave(value, next_step)
    if over then
      return
    end
    over = true
    open = nil
    -- On the way to the next value the mode stays: whatever is typed right behind `Tab` belongs
    -- there, and must not reach the keys of the table.
    if type(next_step) ~= 'number' and M.is_typing() then
      M.stop_typing(options.window)
    end
    if vim.api.nvim_win_is_valid(window) then
      vim.api.nvim_win_close(window, true)
    end
    if vim.api.nvim_win_is_valid(options.window) then
      vim.api.nvim_set_current_win(options.window)
    end
    options.done(value, next_step)
  end

  function self.finish(next_step)
    leave(not over and new_value() or nil, next_step)
  end

  function self.close()
    leave(nil)
  end

  local function resize()
    if over or not vim.api.nvim_win_is_valid(window) then
      return
    end
    local now = vim.api.nvim_buf_get_lines(buffer, 0, -1, false)
    if is_large then
      return
    elseif #now > 1 or is_long(now[1], vim.o.columns - 6) then
      -- Something with several lines was pasted.
      is_large = true
      vim.api.nvim_win_set_config(window, place_large(options, now))
      vim.wo[window].wrap = true
      vim.wo[window].winhighlight = util.FLOAT
      return
    end
    vim.api.nvim_win_set_config(window, place_inline(options, util.width(now[1]) + 1))
    -- It has scrolled while it was too small.
    vim.api.nvim_win_call(window, function()
      vim.fn.winrestview({ leftcol = 0 })
    end)
  end

  function self.fill(value)
    if over then
      return
    end
    is_null = value == vim.NIL
    local shown = is_null and '' or value
    if options.is_document and not is_null then
      shown = require('querent.value').format_json(value) or value
    end
    lines = vim.split(shown, '\n', { plain = true })
    is_large = is_large or #lines > 1
    vim.bo[buffer].modifiable = true
    -- `u` in here goes back to this and not to an empty window.
    vim.bo[buffer].undolevels = -1
    vim.api.nvim_buf_set_lines(buffer, 0, -1, false, lines)
    vim.bo[buffer].undolevels = vim.go.undolevels
    vim.bo[buffer].modified = false
    before, tick = text(), vim.b[buffer].changedtick
    if is_null then
      vim.api.nvim_buf_set_extmark(buffer, null_mark, 0, 0, {
        virt_text = { { '<null>', 'QuerentNull' } },
        virt_text_pos = 'inline',
        right_gravity = true,
      })
    end
    if is_large then
      vim.api.nvim_win_set_config(window, place_large(options, lines))
      vim.wo[window].wrap = true
      vim.wo[window].winhighlight = util.FLOAT
      if options.is_document then
        vim.bo[buffer].syntax = 'json'
      end
    else
      vim.api.nvim_win_set_config(window, place_inline(options, util.width(lines[1]) + 1))
    end
    vim.api.nvim_win_set_cursor(window, options.at_end and { #lines, #lines[#lines] } or { 1, 0 })
    if not M.is_typing() then
      vim.cmd.startinsert({ bang = options.at_end })
    end
  end

  local function map(mode, key, work, desc)
    vim.keymap.set(mode, key, work, { buffer = buffer, nowait = true, silent = true, desc = desc })
  end
  local function finish(next_step)
    return function()
      self.finish(next_step)
    end
  end
  for _, key in ipairs({ '<CR>', '<Esc>', 'q' }) do
    map('n', key, finish(), 'Take this value')
  end
  map('i', '<CR>', function()
    if is_large then
      -- In front of whatever was typed behind it.
      vim.api.nvim_feedkeys(vim.keycode('<CR>'), 'ni', false)
    else
      self.finish()
    end
  end, 'Take this value')
  for _, mode in ipairs({ 'n', 'i' }) do
    map(mode, '<C-c>', self.close, 'Leave the value as it was')
    map(mode, '<Tab>', function()
      if is_large and mode == 'i' then
        vim.api.nvim_feedkeys(vim.keycode('<Tab>'), 'ni', false)
      else
        self.finish(1)
      end
    end, 'Take this value and go to the next one')
    map(mode, '<S-Tab>', finish(-1), 'Take this value and go to the one before')
  end
  vim.api.nvim_create_autocmd('BufWriteCmd', {
    buffer = buffer,
    callback = function()
      -- `:wq` takes the window away right after this.
      local value = new_value()
      vim.bo[buffer].modified = false
      vim.schedule(function()
        leave(value, 'write')
      end)
    end,
  })
  vim.api.nvim_create_autocmd({ 'TextChanged', 'TextChangedI', 'TextChangedP' }, {
    buffer = buffer,
    callback = function()
      vim.api.nvim_buf_clear_namespace(buffer, null_mark, 0, -1)
      resize()
    end,
  })
  vim.api.nvim_create_autocmd('WinLeave', { buffer = buffer, once = true, callback = vim.schedule_wrap(finish()) })
  vim.api.nvim_create_autocmd('BufWipeout', {
    buffer = buffer,
    once = true,
    callback = vim.schedule_wrap(self.close),
  })

  if options.value ~= nil then
    self.fill(options.value)
  else
    vim.api.nvim_buf_set_lines(buffer, 0, -1, false, { '...' })
    vim.bo[buffer].modifiable = false
  end
  return self
end

return M
