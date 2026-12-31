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
--- - `selected`: the number of the item to begin with, or its `text`
---
--- Calls `done` with the item, or with nothing. Returns a function that exchanges the items, for
--- when more is known. The chosen one stays chosen. Without items, `loading` says that they are still
--- on their way: an Enter then waits for them. The function closes the list if it gets nothing.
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
  local height = math.max(1, math.min(options.loading and 15 or #items, 15, vim.o.lines - 9))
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
  for _, window in ipairs(windows) do
    vim.wo[window].winhighlight = util.FLOAT .. ',CursorLine:QuerentSelected'
  end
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

  local shown, selected = items, 1
  --- What was typed when `shown` was last found.
  local typed = ''

  local function choose(text)
    for index, item in ipairs(shown) do
      if item.text == text then
        selected = index
        return true
      end
    end
  end
  if type(options.selected) == 'string' then
    choose(options.selected)
  else
    selected = options.selected or 1
  end

  --- Neovim tells about typed text only when no more keys wait. So every key that depends on it
  --- looks at the line first: a name and Enter can arrive together.
  local function read()
    local now = vim.api.nvim_buf_get_lines(input, 0, 1, false)[1] or ''
    if now ~= typed then
      typed = now
      shown = matching(items, typed)
      selected = 1
      return true
    end
  end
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
      lines = { ' ' .. (#items == 0 and (options.loading or options.empty) or 'Nothing has this name.') }
      highlights = { { { 0, #lines[1], 'QuerentDim' } } }
    end
    vim.api.nvim_buf_clear_namespace(list, marks, 0, -1)
    vim.api.nvim_buf_set_lines(list, 0, -1, false, lines)
    float.highlight(list, highlights)
    vim.api.nvim_win_set_cursor(windows[2], { selected, 0 })
  end

  local finished = false
  --- Enter was pressed before there was anything to choose.
  local is_waiting = false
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
      -- Insert mode ends only behind this, and Neovim moves the cursor to the left for that.
      if vim.api.nvim_get_mode().mode:find('^i') then
        local cursor = vim.api.nvim_win_get_cursor(before)
        local letter = vim.fn.matchstr(vim.api.nvim_get_current_line(), '.', cursor[2])
        vim.api.nvim_win_set_cursor(before, { cursor[1], cursor[2] + #letter })
      end
    end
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
      read()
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
    read()
    selected = selected + height
    draw()
  end)
  map({ '<PageUp>', '<C-u>' }, function()
    read()
    selected = selected - height
    draw()
  end)
  map({ '<CR>' }, function()
    if read() then
      draw()
    end
    if shown[selected] then
      finish(shown[selected])
    else
      is_waiting = options.loading and #items == 0
    end
  end)
  map({ '<Esc>', '<C-c>' }, function()
    finish(nil)
  end)
  vim.keymap.set('i', '<LeftMouse>', function()
    read()
    local mouse = vim.fn.getmousepos()
    if mouse.winid == windows[2] and shown[mouse.line] then
      finish(shown[mouse.line])
    end
  end, { buffer = input })
  vim.api.nvim_create_autocmd({ 'TextChangedI', 'TextChanged' }, {
    buffer = input,
    callback = function()
      if read() then
        draw()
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
  vim.cmd.startinsert()
  return function(new)
    if finished then
      return
    elseif not new then
      finish(nil)
      return
    end
    read()
    local chosen = shown[selected] and shown[selected].text
    items = new
    shown = matching(items, typed)
    if not (chosen and choose(chosen)) then
      selected = 1
      if not chosen and typed == '' and type(options.selected) == 'string' then
        choose(options.selected)
      end
    end
    if is_waiting and shown[selected] then
      finish(shown[selected])
      return
    elseif options.loading and height > #items then
      -- There was room for as many as there could be.
      height = math.max(1, #items)
      place.height = height + 2
      vim.api.nvim_win_set_config(windows[1], place)
      vim.api.nvim_win_set_config(windows[2], { height = height })
    end
    draw()
  end
end

return M
