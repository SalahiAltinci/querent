--- A list to choose from, with a line to type a part of the name.
local float = require('querent.float')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.picker')

--- Nobody scrolls through more. Typing another letter is faster.
local MOST = 200

local function matching(items, typed)
  local words = vim.split(typed:lower(), '%s+', { trimempty = true })
  if #words == 0 then
    return items
  end
  local first, others = {}, {}
  for _, item in ipairs(items) do
    item.lower = item.lower or item.text:lower()
    local is_match = true
    for _, word in ipairs(words) do
      if not item.lower:find(word, 1, true) then
        is_match = false
        break
      end
    end
    if is_match then
      table.insert(vim.startswith(item.lower, words[1]) and first or others, item)
    end
  end
  return vim.list_extend(first, others)
end

--- - `title`, and `empty`: what to say when there is nothing
--- - `items`: each has a `text` to search in and `parts` to show, pairs of a text and its
---   highlight group
--- - `selected`: the number of the item to begin with
---
--- Calls `done` with the item, or with nothing.
function M.pick(options, done)
  local items = options.items
  local width = 56
  for index = 1, math.min(#items, MOST) do
    local text = ''
    for _, part in ipairs(items[index].parts) do
      text = text .. part[1]
    end
    width = math.max(width, util.width(text) + 4)
  end
  width = math.min(width, vim.o.columns - 6)
  local height = math.max(1, math.min(#items, 15, vim.o.lines - 9))
  local place = float.place(width, height + 2, {
    title = options.title,
    footer = 'Type to search, arrows move, Enter takes, Esc leaves',
  })
  width = place.width
  height = math.max(1, place.height - 2)
  local before = vim.api.nvim_get_current_win()

  local frame = vim.api.nvim_create_buf(false, true)
  local list = vim.api.nvim_create_buf(false, true)
  local input = vim.api.nvim_create_buf(false, true)
  local rule = { ('─'):rep(width) }
  vim.api.nvim_buf_set_lines(frame, 0, -1, false, { '', rule[1] })
  local windows = { vim.api.nvim_open_win(frame, false, place) }
  local inside = { relative = 'win', win = windows[1], style = 'minimal', border = 'none', zindex = 60 }
  windows[2] = vim.api.nvim_open_win(
    list,
    false,
    vim.tbl_extend('error', inside, { row = 2, col = 0, width = width, height = height })
  )
  windows[3] = vim.api.nvim_open_win(
    input,
    true,
    vim.tbl_extend('error', inside, { row = 0, col = 1, width = width - 1, height = 1 })
  )
  vim.wo[windows[2]].cursorline = true
  vim.wo[windows[2]].wrap = false
  vim.wo[windows[2]].winhighlight = 'CursorLine:QuerentSelected'
  vim.wo[windows[3]].wrap = false
  for _, buffer in ipairs({ frame, list, input }) do
    vim.bo[buffer].bufhidden = 'wipe'
  end
  -- Completion plugins look at these. There is nothing to complete here.
  vim.b[input].completion = false
  vim.b[input].minicompletion_disable = true
  if package.loaded['cmp'] then
    pcall(function()
      require('cmp').setup.buffer({ enabled = false })
    end)
  end

  local shown, selected = items, options.selected or 1
  local function draw()
    selected = math.max(1, math.min(selected, #shown, MOST))
    local lines, highlights = {}, {}
    for index = 1, math.min(#shown, MOST) do
      local text = ' '
      highlights[index] = {}
      for _, part in ipairs(shown[index].parts) do
        if part[2] then
          table.insert(highlights[index], { #text, #text + #part[1], part[2] })
        end
        text = text .. part[1]
      end
      lines[index] = text
    end
    if #lines == 0 then
      lines = { ' ' .. (#items == 0 and options.empty or 'Nothing has this name.') }
      highlights = { { { 0, #lines[1], 'QuerentDim' } } }
    end
    vim.api.nvim_buf_clear_namespace(list, marks, 0, -1)
    vim.api.nvim_buf_set_lines(list, 0, -1, false, lines)
    float.highlight(list, highlights)
    vim.api.nvim_win_set_cursor(windows[2], { selected, 0 })
  end

  local finished = false
  local function finish(item)
    if finished then
      return
    end
    finished = true
    vim.cmd.stopinsert()
    for index = 3, 1, -1 do
      pcall(vim.api.nvim_win_close, windows[index], true)
    end
    if vim.api.nvim_win_is_valid(before) then
      vim.api.nvim_set_current_win(before)
    end
    -- Insert mode ends only after this.
    vim.schedule(function()
      done(item)
    end)
  end
  local function map(keys, work)
    for _, key in ipairs(keys) do
      vim.keymap.set({ 'i', 'n' }, key, work, { buffer = input, nowait = true })
    end
  end
  local function move(by)
    return function()
      local count = math.min(#shown, MOST)
      if count > 0 then
        selected = (selected - 1 + by) % count + 1
        draw()
      end
    end
  end
  map({ '<Down>', '<C-n>', '<Tab>', '<C-j>' }, move(1))
  map({ '<Up>', '<C-p>', '<S-Tab>', '<C-k>' }, move(-1))
  map({ '<PageDown>', '<C-d>' }, function()
    selected = selected + height
    draw()
  end)
  map({ '<PageUp>', '<C-u>' }, function()
    selected = selected - height
    draw()
  end)
  map({ '<CR>' }, function()
    finish(shown[selected])
  end)
  map({ '<Esc>', '<C-c>' }, function()
    finish(nil)
  end)
  vim.keymap.set('i', '<LeftMouse>', function()
    local mouse = vim.fn.getmousepos()
    if mouse.winid == windows[2] and shown[mouse.line] then
      finish(shown[mouse.line])
    end
  end, { buffer = input })
  vim.api.nvim_create_autocmd({ 'TextChangedI', 'TextChanged' }, {
    buffer = input,
    callback = function()
      shown = matching(items, vim.api.nvim_buf_get_lines(input, 0, 1, false)[1] or '')
      selected = 1
      draw()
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
  vim.cmd.startinsert()
end

return M
