--- A list to choose from, with a line to type a part of the name.
local float = require('querent.float')
local typing = require('querent.typing')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.picker')

--- Nobody scrolls through more. Typing another letter is faster.
local MOST = 200

local function matching(items, typed, smartcase)
  -- As in Neovim: with a capital letter, exactly that.
  local is_exact = smartcase and typed:find('%u') ~= nil
  local words = vim.split(is_exact and typed or typed:lower(), '%s+', { trimempty = true })
  if #words == 0 then
    return items
  end
  local first, others = {}, {}
  for _, item in ipairs(items) do
    item.lower = item.lower or item.text:lower()
    local text = is_exact and item.text or item.lower
    local is_match = true
    for _, word in ipairs(words) do
      if not text:find(word, 1, true) then
        is_match = false
        break
      end
    end
    if is_match then
      table.insert(vim.startswith(text, words[1]) and first or others, item)
    end
  end
  return vim.list_extend(first, others)
end

local function parts_of(item)
  return type(item.parts) == 'function' and item.parts() or item.parts
end

--- Keeps completion plugins away from the current buffer, a line to type in. There is nothing to
--- complete here.
function M.no_completion(input)
  vim.b[input].completion = false
  vim.b[input].minicompletion_disable = true
  if package.loaded['cmp'] then
    pcall(function()
      require('cmp').setup.buffer({ enabled = false })
    end)
  end
end

--- - `title`, and `empty`: what to say when there is nothing
--- - `items`: each has a `text` to search in and `parts` to show, pairs of a text and its
---   highlight group, or a function that returns them
--- - `selected`: the number of the item to begin with, or its `text`
---
--- - `nothing`: what to say when nothing has what is typed
--- - `create`: gets what is typed and returns another item for the end of the list, or nothing
--- - `smartcase`: a capital letter in what is typed counts. Names are found without it
--- - `looks_first`: a click only chooses, and the second one takes
--- - `footer`: what the keys do, instead of the usual text
--- - `preview`: gets an item and returns the text to show in full below the list, SQL
---
--- Calls `done` with the item and all that were found with it, or with nothing. Returns a function that
--- exchanges the items, for when more is known. The chosen one stays chosen. Without items, `loading`
--- says that they are still on their way: an Enter then waits for them. The function closes the list if
--- it gets nothing.
function M.pick(options, done)
  local items = options.items
  local width = 56
  for index = 1, math.min(#items, MOST) do
    local text = ''
    for _, part in ipairs(parts_of(items[index])) do
      text = text .. part[1]
    end
    width = math.max(width, util.width(text) + 4)
  end
  local footer = options.footer or 'Type to search, arrows move, Enter takes, Esc leaves'
  width = math.max(width, util.width(options.title) + 4, util.width(footer) + 4)
  -- What is shown in full needs room, and nobody knows how much before it is chosen.
  width = math.min(options.preview and 120 or width, vim.o.columns - 6)
  local most = options.loading and 15 or #items + (options.create and 1 or 0)
  local height = math.max(1, math.min(most, 15, vim.o.lines - 9))
  --- Of the part below the list, with the line above it.
  local below = 0
  if options.preview then
    local room = vim.o.lines - vim.o.cmdheight - 6
    height = math.max(3, math.min(15, math.floor(room / 2)))
    below = math.max(2, math.min(14, room - height))
  end
  local place = float.place(width, height + 2 + below, {
    title = options.title,
    footer = footer,
  })
  width = place.width
  height = math.max(1, place.height - 2 - below)
  local before = typing.remember()

  local frame = vim.api.nvim_create_buf(false, true)
  local list = vim.api.nvim_create_buf(false, true)
  local input = vim.api.nvim_create_buf(false, true)
  local rule = { ('─'):rep(width) }
  local background = { '', rule[1] }
  if options.preview then
    for index = 1, height do
      background[2 + index] = ''
    end
    table.insert(background, rule[1])
  end
  vim.api.nvim_buf_set_lines(frame, 0, -1, false, background)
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
  local preview
  if options.preview then
    preview = vim.api.nvim_create_buf(false, true)
    windows[4] = vim.api.nvim_open_win(
      preview,
      false,
      vim.tbl_extend('error', inside, { row = 3 + height, col = 1, width = width - 1, height = below - 1 })
    )
    vim.wo[windows[4]].wrap = true
    vim.wo[windows[4]].linebreak = true
    vim.wo[windows[4]].breakindent = true
    -- Not the filetype, which would start language servers and other plugins.
    vim.bo[preview].syntax = 'sql'
  end
  vim.wo[windows[2]].cursorline = true
  vim.wo[windows[2]].wrap = false
  for _, window in ipairs(windows) do
    vim.wo[window].winhighlight = util.FLOAT .. ',CursorLine:QuerentSelected'
  end
  vim.wo[windows[3]].wrap = false
  for _, buffer in ipairs({ frame, list, input, preview }) do
    vim.bo[buffer].bufhidden = 'wipe'
  end
  M.no_completion(input)

  --- What was typed when `shown` was last found.
  local typed = ''
  --- The items that have what is typed.
  local function find()
    local found = matching(items, typed, options.smartcase)
    local new = options.create and options.create(typed)
    return new and vim.list_extend(vim.list_extend({}, found), { new }) or found
  end
  local shown, selected = find(), 1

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
      shown = find()
      selected = 1
      return true
    end
  end
  local previewed
  --- Shows the chosen item in full, and says how many lines don't fit.
  local function draw_preview()
    local item = shown[selected]
    if not preview or item == previewed then
      return
    end
    previewed = item
    local lines = item and vim.split(options.preview(item), '\r?\n') or { '' }
    vim.api.nvim_buf_set_lines(preview, 0, -1, false, lines)
    vim.api.nvim_win_set_cursor(windows[4], { 1, 0 })
    local all = vim.api.nvim_win_text_height(windows[4], {}).all
    local text = rule[1]
    if all > below - 1 then
      local note = (' %d lines, Ctrl-F and Ctrl-B scroll '):format(all)
      text = '──' .. note .. ('─'):rep(math.max(0, width - 2 - #note))
    end
    vim.api.nvim_buf_set_lines(frame, 2 + height, 3 + height, false, { text })
  end
  local function draw()
    selected = math.max(1, math.min(selected, #shown, MOST))
    local lines, highlights = {}, {}
    for index = 1, math.min(#shown, MOST) do
      local text = ' '
      highlights[index] = {}
      for _, part in ipairs(parts_of(shown[index])) do
        -- Grey is hard to read on the color of the chosen line.
        if part[2] and not (index == selected and part[2] == 'QuerentDim') then
          table.insert(highlights[index], { #text, #text + #part[1], part[2] })
        end
        text = text .. part[1]
      end
      lines[index] = text
    end
    if #lines == 0 then
      lines = { ' ' .. (#items == 0 and (options.loading or options.empty) or options.nothing or 'Nothing has this name.') }
      highlights = { { { 0, #lines[1], 'QuerentDim' } } }
    end
    vim.api.nvim_buf_clear_namespace(list, marks, 0, -1)
    vim.api.nvim_buf_set_lines(list, 0, -1, false, lines)
    float.highlight(list, highlights)
    vim.api.nvim_win_set_cursor(windows[2], { selected, 0 })
    draw_preview()
  end

  local finished = false
  --- Enter was pressed before there was anything to choose.
  local is_waiting = false
  local function finish(item)
    if finished then
      return
    end
    finished = true
    for index = #windows, 1, -1 do
      pcall(vim.api.nvim_win_close, windows[index], true)
    end
    typing.back(before, function()
      done(item, item and shown)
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
  map({ '<PageUp>' }, function()
    read()
    selected = selected - height
    draw()
  end)
  map({ '<C-u>' }, function()
    vim.api.nvim_buf_set_lines(input, 0, -1, false, { '' })
    if read() then
      draw()
    end
  end)
  if preview then
    for key, command in pairs({ ['<C-f>'] = '<C-d>', ['<C-b>'] = '<C-u>' }) do
      map({ key }, function()
        vim.api.nvim_win_call(windows[4], function()
          util.normal(command)
        end)
      end)
    end
  end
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
  local clicked
  map({ '<LeftMouse>', '<2-LeftMouse>' }, function()
    read()
    local mouse = vim.fn.getmousepos()
    local item = mouse.winid == windows[2] and shown[mouse.line]
    if not item then
      return
    elseif options.looks_first and clicked ~= item then
      clicked, selected = item, mouse.line
      draw()
    else
      finish(item)
    end
  end)
  -- The rest of a click, which would otherwise reach the window behind.
  map({ '<LeftRelease>', '<2-LeftRelease>', '<LeftDrag>', '<RightMouse>', '<MiddleMouse>' }, function() end)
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
    shown = find()
    if not (chosen and choose(chosen)) then
      selected = 1
      if not chosen and typed == '' and type(options.selected) == 'string' then
        choose(options.selected)
      end
    end
    if is_waiting and shown[selected] then
      finish(shown[selected])
      return
    elseif options.loading and not preview and height > #items then
      -- There was room for as many as there could be.
      height = math.max(1, #items)
      place.height = height + 2
      vim.api.nvim_win_set_config(windows[1], place)
      vim.api.nvim_win_set_config(windows[2], { height = height })
    end
    -- Now everything is known, also that there is nothing.
    options.loading = nil
    draw()
  end
end

return M
