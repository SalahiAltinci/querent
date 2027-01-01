--- A small window over a value of a result, in which it is changed as text. A value that has
--- several lines or doesn't fit there gets a larger window.
---
--- Nothing that somebody types gets lost: every way out of the window takes the value but
--- `Ctrl-C`, `:q!` and `ZQ`, and `u` in the result takes it back.
---
--- What is typed is what gets stored. So nothing that the user has set up for files may change a
--- text here: no line breaks at a width, no abbreviations, no mappings of the insert mode.
local float = require('querent.float')
local util = require('querent.util')

local M = {}

local NAME = 'querent://value'
local null_mark = vim.api.nvim_create_namespace('querent.cell')
local selection = vim.api.nvim_create_namespace('querent.cell.selection')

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

--- What the keys do at this moment. How to get out counts more than how to go on, so each comes with
--- a number, and those with the highest go first where there is no room.
local function ways(is_typing, makes_lines, is_large, is_selected)
  local leave, next_one = { 'Ctrl-C leaves it as it was', 2 }, { 'Tab next column', 4 }
  if not is_typing then
    return is_large and { { 'Enter or Esc takes it', 1 }, { 'i goes on typing', 5 }, leave }
      or { { 'Enter or Esc takes it', 1 }, { 'Up Down too', 3 }, { 'i goes on typing', 5 }, leave }
  elseif is_selected then
    return { { 'typing replaces it', 1 }, { 'End keeps it and goes on', 3 }, { 'Enter takes it', 5 }, next_one, leave }
  elseif makes_lines then
    return { { 'Enter new line', 3 }, { 'Esc Enter takes it', 1 }, next_one, leave }
  elseif is_large then
    return { { 'Enter takes it', 1 }, { 'Ctrl-J new line', 3 }, next_one, leave }
  end
  return { { 'Enter or Esc Esc takes it', 1 }, next_one, leave }
end

--- As many of them as fit, as one text.
function M.ways_in(list, room)
  list = vim.list_extend({}, list)
  while true do
    local text = table.concat(
      vim.tbl_map(function(way)
        return way[1]
      end, list),
      ' · '
    )
    if #list <= 1 or util.width(text) <= room then
      return util.shorten(text, math.max(1, room))
    end
    local least = 1
    for index, way in ipairs(list) do
      least = way[2] > list[least][2] and index or least
    end
    table.remove(list, least)
  end
end

--- With all that the footer can say.
local LONGEST_FOOTER = 86

local function place_large(options, lines, footer)
  local width, height = LONGEST_FOOTER, 0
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
    footer = footer,
  })
  place.zindex = 60
  return place
end

--- Settings that would change what is typed, or what is there.
local function protect(buffer)
  for name, value in pairs({
    textwidth = 0,
    wrapmargin = 0,
    formatoptions = '',
    formatexpr = '',
    autoindent = false,
    smartindent = false,
    cindent = false,
    lisp = false,
    indentexpr = '',
    indentkeys = '',
    expandtab = false,
    softtabstop = 0,
    fixendofline = false,
    completefunc = '',
    omnifunc = '',
    swapfile = false,
    undofile = false,
  }) do
    vim.bo[buffer][name] = value
  end
  -- Each stands for itself here.
  for _, found in ipairs(vim.fn.maplist(true)) do
    if found.abbr == 1 and found.buffer == 0 and (found.mode:find('[i!]')) then
      pcall(vim.keymap.set, 'ia', found.lhs, found.lhs, { buffer = buffer, desc = 'Querent: Nothing' })
    end
  end
  for _, found in ipairs(vim.api.nvim_get_keymap('i')) do
    local target = (found.rhs or ''):lower()
    -- `jk` for `Esc` changes no text, and fingers rely on it. Neovim's own keys stay too.
    local is_harmless = target == '<esc>' or target == '<c-c>' or target == '<c-[>' or (found.desc or ''):find('^:help')
    if not is_harmless and not found.lhs:find('^<Plug>') and not found.lhs:find('^<SNR>') then
      pcall(vim.keymap.set, 'i', found.lhs, found.lhs, { buffer = buffer, desc = 'Querent: Nothing' })
    end
  end
end

--- Takes away mappings that a plugin gives to every buffer, such as one that closes brackets.
local function evict(buffer)
  if not vim.api.nvim_buf_is_valid(buffer) then
    return
  end
  for _, mode in ipairs({ 'i', 'n' }) do
    for _, found in ipairs(vim.api.nvim_buf_get_keymap(buffer, mode)) do
      if not (found.desc or ''):find('^Querent: ') then
        pcall(vim.keymap.del, mode, found.lhs, { buffer = buffer })
      end
    end
  end
end

--- Where a letter of a value is: the bytes before it. `letters` counts from 0, in the way in which
--- the table shows the value.
local function bytes_before(value, letters)
  local at = 1
  for _ = 1, letters do
    if at > #value then
      break
    elseif value:sub(at, at + 1) == '\r\n' then
      at = at + 2
    else
      local byte = value:byte(at)
      at = at + (byte < 0x80 and 1 or byte < 0xe0 and 2 or byte < 0xf0 and 3 or 4)
    end
  end
  return math.min(at - 1, #value)
end

--- The same place in a text that differs only in its spaces and line breaks.
local function same_place(from, bytes, to)
  local _, wanted = from:sub(1, bytes):gsub('%S', '')
  -- Before the next letter, and not behind the last one.
  local at = 0
  for _ = 0, wanted do
    local next_one = to:find('%S', at + 1)
    if not next_one then
      return #to
    end
    at = next_one
  end
  return at - 1
end

--- Opens the window at once, because whatever is typed next has to go there.
---
--- - `window`, `line`, `byte`, `width`: where the value is on the screen
--- - `value`: a text or `vim.NIL`, or nothing if it is still to come, see `fill`
--- - `unset`: what the table shows in place of no value
--- - `title`: of the column
--- - `at`: where typing begins: `end`, or the number of letters of the value before it
--- - `is_empty`: begin with nothing instead of the value. Whoever types nothing then and leaves with
---   `Esc` leaves the value as it was
--- - `is_selected`: the value is there as if it was selected: what is typed takes its place, and an
---   arrow key keeps it
--- - `large`: whatever the value is
--- - `save_keys`: take the value and save
--- - `window_keys`: take the value, once typing is over, and do in the table what they do there
--- - `is_json`: gets the large window, where `Enter` makes a line
--- - `is_document`: JSON that the database writes in its own way, so spaces and line breaks between
---   its parts mean nothing
--- - `changed`: gets what the keys do, whenever that changes
--- - `take`: gets a new value at once, while Neovim is already leaving
--- - `closed`: the window is about to go
--- - `done`: gets the new value, or nothing if it is the same, and what comes next: `write`, by how
---   many `columns` to go on, or by how many `rows`. In the first case Neovim may still be in insert
---   mode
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
  protect(buffer)
  pcall(vim.api.nvim_buf_set_name, buffer, ('%s/%d'):format(NAME, buffer))
  -- For plugins that complete words of a file.
  vim.b[buffer].completion = false
  local value = options.value
  local is_large = options.large
    or value == nil
    or (options.is_json and value ~= vim.NIL and not options.is_empty)
    or (value ~= vim.NIL and not options.is_empty and is_long(value, vim.o.columns - 20))
  local lines = { '' }
  local window = vim.api.nvim_open_win(
    buffer,
    true,
    is_large and place_large(options, lines) or place_inline(options, 0)
  )
  util.plain_window(window, { wrap = is_large, linebreak = true, cursorline = false, list = false })
  vim.wo[window].winhighlight = is_large and util.FLOAT or 'NormalFloat:QuerentEditing'
  local before, tick
  local is_null = false
  local over, taken = false, false
  local is_helping = false
  --- What the user had made of it when the window went away by itself.
  local captured
  local is_selected = false
  --- Where typing begins, for a paste that comes before it has begun.
  local first_place
  --- Letters that take the place of the selected value, and aren't in the buffer yet.
  local typed

  local function text()
    return table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, false), '\n')
  end

  --- What the user has made of it, or nothing if that is the same. `is_meant` when a key has said
  --- so, and an empty text is meant too.
  local function new_value(is_meant)
    if not captured then
      self.flush()
    end
    if captured then
      return captured.value
    elseif not before or not vim.api.nvim_buf_is_valid(buffer) then
      return nil
    end
    local is_untouched = vim.b[buffer].changedtick == tick
    if is_untouched and not (options.is_empty and is_meant) then
      return nil
    end
    local now = text()
    -- Who has typed something into a null and has taken it out again wants an empty text.
    return (is_null or options.is_empty or now ~= before) and now or nil
  end

  local function leave(new, next_step)
    if over then
      return
    end
    over = true
    open = nil
    options.closed()
    -- On the way to the next value the mode stays: whatever is typed right behind `Tab` belongs
    -- there, and must not reach the keys of the table.
    local goes_on = type(next_step) == 'table' and next_step.columns
    if not goes_on and M.is_typing() then
      M.stop_typing(options.window)
    end
    if vim.api.nvim_win_is_valid(window) then
      vim.api.nvim_win_close(window, true)
    end
    if vim.api.nvim_win_is_valid(options.window) then
      vim.api.nvim_set_current_win(options.window)
    end
    options.done(new, next_step)
  end

  --- `is_meant`: with a key that takes the value, also if nothing was typed.
  function self.finish(next_step, is_meant)
    local new
    if not over and not taken then
      new = new_value(is_meant)
    end
    leave(new, next_step)
  end

  function self.close()
    leave(nil)
  end

  --- Takes the value without closing the window, which can't close at this moment.
  function self.take_now()
    if over or taken then
      return
    end
    local new = new_value(false)
    taken = true
    if new then
      options.take(new)
    end
    if vim.api.nvim_buf_is_valid(buffer) then
      vim.bo[buffer].modified = false
    end
  end

  --- Whether `Enter` makes a line.
  local function makes_lines()
    return is_large and (options.is_json or vim.api.nvim_buf_line_count(buffer) > 1)
  end

  local function current_ways()
    return ways(M.is_typing(), makes_lines(), is_large, is_selected)
  end

  local function footer()
    return M.ways_in(current_ways(), math.floor(vim.o.columns * 0.9) - 4)
  end

  local function show_ways()
    if over or not vim.api.nvim_win_is_valid(window) then
      return
    end
    if is_large then
      local width = vim.api.nvim_win_get_width(window)
      vim.api.nvim_win_set_config(window, {
        title = (' %s '):format(util.shorten(options.title, width - 4)),
        footer = (' %s '):format(M.ways_in(current_ways(), width - 4)),
      })
    end
    options.changed(current_ways())
  end

  local function grow(now)
    local place = place_large(options, now, footer())
    local has = vim.api.nvim_win_get_config(window)
    if is_large and place.height <= has.height and place.width <= has.width then
      return
    end
    is_large = true
    vim.api.nvim_win_set_config(window, place)
    vim.wo[window].wrap = true
    vim.wo[window].winhighlight = util.FLOAT
    vim.api.nvim_win_call(window, function()
      -- From the first line, if there is room for all of them.
      if #now < place.height then
        vim.fn.winrestview({ topline = 1, leftcol = 0 })
      end
    end)
  end

  local function resize()
    if over or not vim.api.nvim_win_is_valid(window) then
      return
    end
    local now = vim.api.nvim_buf_get_lines(buffer, 0, -1, false)
    if is_large or #now > 1 or is_long(now[1], vim.o.columns - 6) then
      grow(now)
      return
    end
    vim.api.nvim_win_set_config(window, place_inline(options, util.width(now[1]) + 1))
    -- It has scrolled while it was too small.
    vim.api.nvim_win_call(window, function()
      vim.fn.winrestview({ leftcol = 0 })
    end)
  end

  --- The value isn't selected any more, and what is there stays.
  local function deselect()
    if is_selected then
      is_selected = false
      vim.api.nvim_buf_clear_namespace(buffer, selection, 0, -1)
      show_ways()
    end
  end

  --- Takes the selected value away, for what is typed or pasted next.
  local function empty()
    is_selected = false
    vim.api.nvim_buf_clear_namespace(buffer, selection, 0, -1)
    if text() ~= '' then
      vim.api.nvim_buf_set_lines(buffer, 0, -1, false, { '' })
      vim.api.nvim_win_set_cursor(window, { 1, 0 })
      resize()
    end
    show_ways()
  end

  --- Puts the letters in that have been typed over the selected value.
  function self.flush()
    if typed and vim.api.nvim_buf_is_valid(buffer) then
      local letters = typed
      typed = nil
      empty()
      vim.api.nvim_buf_set_lines(buffer, 0, -1, false, { letters })
      if vim.api.nvim_win_is_valid(window) then
        vim.api.nvim_win_set_cursor(window, { 1, #letters })
      end
      resize()
      show_ways()
    end
  end

  function self.paste(lines_of_it)
    self.flush()
    if is_selected then
      empty()
    end
    vim.api.nvim_put(lines_of_it, 'c', false, true)
  end

  function self.paste_first(lines_of_it)
    if is_selected then
      empty()
      first_place = { 1, 0 }
    end
    local at = first_place or { 1, 0 }
    vim.api.nvim_buf_set_text(buffer, at[1] - 1, at[2], at[1] - 1, at[2], lines_of_it)
    local line = at[1] + #lines_of_it - 1
    local column = #lines_of_it[#lines_of_it] + (#lines_of_it == 1 and at[2] or 0)
    first_place = { line, column }
    resize()
    vim.api.nvim_win_set_cursor(window, first_place)
    if not M.is_typing() then
      vim.cmd.startinsert({ bang = column >= #vim.api.nvim_buf_get_lines(buffer, line - 1, line, false)[1] })
    end
  end

  function self.is_here()
    return not over and before ~= nil and vim.api.nvim_get_current_buf() == buffer and M.is_typing()
  end

  function self.fill(new)
    if over then
      return
    end
    is_null = new == vim.NIL
    local shown = (is_null or options.is_empty) and '' or new
    local place = type(options.at) == 'number' and not is_null and bytes_before(new, options.at) or 0
    if options.is_document and shown ~= '' then
      local formatted = require('querent.value').format_json(new)
      if formatted then
        place = same_place(new, place, formatted)
        shown = formatted
      end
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
    if is_null and not options.is_empty then
      vim.api.nvim_buf_set_extmark(buffer, null_mark, 0, 0, {
        virt_text = { { options.unset or '<null>', 'QuerentNull' } },
        virt_text_pos = 'inline',
        right_gravity = true,
      })
    end
    if is_large then
      vim.api.nvim_win_set_config(window, place_large(options, lines, footer()))
      vim.wo[window].wrap = true
      vim.wo[window].winhighlight = util.FLOAT
      if options.is_json then
        vim.bo[buffer].syntax = 'json'
      end
    else
      vim.api.nvim_win_set_config(window, place_inline(options, util.width(lines[1]) + 1))
    end
    local line, column = #lines, #lines[#lines]
    if options.at ~= 'end' then
      local part = shown:sub(1, place)
      local _, breaks = part:gsub('\n', '')
      line, column = breaks + 1, #part:match('[^\n]*$')
    end
    vim.api.nvim_win_set_cursor(window, { line, column })
    first_place = { line, column }
    if not M.is_typing() then
      vim.cmd.startinsert({ bang = column >= #lines[line] })
    end
    if options.is_selected and shown ~= '' then
      is_selected = true
      for number, its in ipairs(lines) do
        vim.api.nvim_buf_set_extmark(buffer, selection, number - 1, 0, { end_col = #its, hl_group = 'Visual' })
      end
    end
    show_ways()
  end

  local function map(mode, key, work, desc)
    vim.keymap.set(mode, key, work, { buffer = buffer, nowait = true, silent = true, desc = 'Querent: ' .. desc })
  end
  --- As if the key had no mapping, in front of whatever was typed behind it.
  local function press(key)
    vim.api.nvim_feedkeys(vim.keycode(key), 'ni', false)
  end
  for _, key in ipairs({ '<BS>', '<C-h>', '<Del>', '<C-u>' }) do
    map('i', key, function()
      self.flush()
      if is_selected then
        empty()
      else
        press(key)
      end
    end, 'Take letters away')
  end
  for _, key in ipairs({ '<Left>', '<Right>', '<Up>', '<Down>', '<Home>', '<End>', '<S-Left>', '<S-Right>', '<C-Left>', '<C-Right>', '<C-o>', '<C-w>' }) do
    map('i', key, function()
      self.flush()
      deselect()
      press(key)
    end, 'Keep the value and go on in it')
  end
  -- A line that was copied as a whole comes without its end.
  map('i', '<C-r>', function()
    self.flush()
    local ok, name = pcall(vim.fn.getcharstr)
    if not ok or name == vim.keycode('<Esc>') then
      return
    elseif not name:find('^[%w"+*%-_.:%%#/]$') then
      press('<C-r>' .. (name == '<' and '<lt>' or name))
      return
    end
    M.paste(vim.split(vim.fn.getreg(name), '\n', { plain = true }))
  end, 'Put in a register')
  for key, is_behind in pairs({ p = true, P = false }) do
    map('n', key, function()
      local text_there = util.without_last_break(vim.fn.getreg(vim.v.register))
      vim.api.nvim_put(vim.split(text_there, '\n', { plain = true }), 'c', is_behind, true)
    end, 'Put in what was copied')
  end
  for _, key in ipairs({ '<CR>', '<Esc>', 'q' }) do
    map('n', key, function()
      self.finish(nil, key == '<CR>')
    end, 'Take this value')
  end
  map('i', '<CR>', function()
    self.flush()
    -- A selected value is as it was, and whoever goes through a row takes it like that.
    if makes_lines() and not is_selected then
      press('<CR>')
    else
      self.finish(nil, true)
    end
  end, 'Take this value')
  map('i', '<C-j>', function()
    self.flush()
    deselect()
    press('<CR>')
  end, 'Begin another line')
  for key, by in pairs({ ['<Down>'] = 1, ['<Up>'] = -1, j = 1, k = -1 }) do
    map('n', key, function()
      if is_large then
        press(key)
      else
        self.finish({ rows = by }, true)
      end
    end, 'Take this value and go on')
  end
  for _, mode in ipairs({ 'n', 'i' }) do
    map(mode, '<C-c>', self.close, 'Leave the value as it was')
    for _, key in ipairs(options.save_keys) do
      map(mode, key, function()
        self.finish('write', true)
      end, 'Take this value and save all changes')
    end
    map(mode, '<Tab>', function()
      self.finish({ columns = 1 }, true)
    end, 'Take this value and go to the next one')
    map(mode, '<S-Tab>', function()
      self.finish({ columns = -1 }, true)
    end, 'Take this value and go to the one before')
  end
  map('n', 'ZQ', self.close, 'Leave the value as it was')
  -- What leads to another window takes the value first, and then does what it does in the table.
  local function go(key, count)
    self.finish(nil, true)
    vim.api.nvim_feedkeys((count > 0 and count or '') .. key, 'mi', false)
  end
  for _, key in ipairs(options.window_keys) do
    map('n', key, function()
      go(vim.keycode(key), vim.v.count)
    end, 'Take this value and go there')
  end
  map('n', '<C-w>', function()
    local count, typed = vim.v.count, vim.keycode('<C-w>')
    local key
    repeat
      local ok
      ok, key = pcall(vim.fn.getcharstr, -1, { cursor = 'keep' })
      if not ok or key == vim.keycode('<Esc>') or key == vim.keycode('<C-c>') then
        return
      end
      typed = typed .. key
    until not key:find('^%d$')
    if key == 'c' or key == 'q' or key == vim.keycode('<C-q>') then
      -- As for any window: only this one closes.
      self.finish(nil, true)
    else
      go(typed, count)
    end
  end, 'Take this value and go to another window')
  map('n', 'g?', function()
    is_helping = true
    float.show({
      title = 'Changing a value',
      lines = {
        ' Enter            Take the value. With several lines or JSON: a new line',
        ' Ctrl-J           A new line, whatever the value is',
        ' Tab, Shift-Tab   Take it and go to the next column, or the one before.',
        '                  What you type there replaces the value. An arrow key keeps it',
        ' Ctrl-U           Empty the value up to the cursor',
        ' Esc              Stop typing. Esc again takes the value, and so does Enter',
        ' Up, Down         After Esc: take it and go to another row',
        ' Ctrl-W           After Esc: take it and go to another window, as in `Ctrl-W k`.',
        '                  `Ctrl-W c` only takes it',
        ' Ctrl-S, :w       Take it, and show all changes as SQL to save them',
        ' Ctrl-C, :q!      Leave the value as it was',
      },
    })
  end, 'Show these keys')
  vim.schedule(function()
    evict(buffer)
  end)
  -- After those of the plugins, which were there before.
  vim.api.nvim_create_autocmd({ 'BufEnter', 'BufWinEnter', 'WinEnter', 'InsertEnter' }, {
    buffer = buffer,
    callback = function()
      evict(buffer)
    end,
  })
  vim.api.nvim_create_autocmd({ 'InsertEnter', 'InsertLeave' }, {
    buffer = buffer,
    callback = vim.schedule_wrap(function()
      evict(buffer)
      show_ways()
    end),
  })
  vim.api.nvim_create_autocmd('InsertCharPre', {
    buffer = buffer,
    callback = function()
      -- The buffer can't change at this moment. So the letters wait until it can, in their order.
      if is_selected or typed then
        typed = (typed or '') .. vim.v.char
        vim.v.char = ''
        is_selected = false
        vim.schedule(self.flush)
      end
    end,
  })
  vim.api.nvim_create_autocmd({ 'CursorMovedI', 'InsertLeave' }, {
    buffer = buffer,
    callback = function(event)
      -- With the mouse, for example. The first of these events comes from `fill`.
      local at = is_selected and vim.api.nvim_win_get_cursor(window)
      local last = vim.api.nvim_buf_line_count(buffer)
      if at and (event.event == 'InsertLeave' or at[1] ~= last or at[2] < #vim.api.nvim_get_current_line()) then
        deselect()
      end
    end,
  })
  vim.api.nvim_create_autocmd('BufWriteCmd', {
    buffer = buffer,
    callback = function()
      -- `:wq` takes the window away right after this, and `:wqall` ends Neovim.
      self.take_now()
      vim.schedule(function()
        leave(nil, 'write')
      end)
    end,
  })
  vim.api.nvim_create_autocmd('QuitPre', {
    buffer = buffer,
    callback = function()
      -- The window goes, and its text with it.
      captured = { value = not M.is_forced_quit() and new_value(false) or nil }
      vim.bo[buffer].modified = false
      vim.schedule(function()
        self.finish()
      end)
    end,
  })
  vim.api.nvim_create_autocmd({ 'TextChanged', 'TextChangedI', 'TextChangedP' }, {
    buffer = buffer,
    callback = function()
      if vim.b[buffer].changedtick == tick then
        -- This was `fill`.
        return
      end
      vim.api.nvim_buf_clear_namespace(buffer, null_mark, 0, -1)
      resize()
      show_ways()
      evict(buffer)
    end,
  })
  vim.api.nvim_create_autocmd('WinEnter', {
    buffer = buffer,
    callback = function()
      is_helping = false
    end,
  })
  vim.api.nvim_create_autocmd('WinLeave', {
    buffer = buffer,
    callback = function()
      if is_helping or over then
        return
      end
      if not captured and not taken then
        captured = { value = new_value(false) }
      end
      vim.schedule(function()
        self.finish()
      end)
    end,
  })
  vim.api.nvim_create_autocmd('BufWipeout', {
    buffer = buffer,
    once = true,
    callback = vim.schedule_wrap(function()
      self.finish()
    end),
  })

  if value ~= nil then
    self.fill(value)
  else
    vim.api.nvim_buf_set_lines(buffer, 0, -1, false, { '...' })
    vim.bo[buffer].modifiable = false
    show_ways()
  end
  return self
end

--- The last command line, because nothing else tells `:quit` from `:quit!`.
local last_command = {}

vim.api.nvim_create_autocmd('CmdlineLeave', {
  group = vim.api.nvim_create_augroup('querent.cell', {}),
  pattern = ':',
  callback = function()
    last_command = { text = vim.fn.getcmdline(), at = vim.uv.hrtime() }
  end,
})

--- Puts a text into the open value, at the cursor, without the line break at its end. Returns whether somebody is typing in one.
function M.paste(lines)
  if not open or not open.is_here() then
    return false
  end
  open.paste(vim.split(util.without_last_break(table.concat(lines, '\n')), '\n', { plain = true }))
  return true
end

--- The same right after the window has opened, when Neovim hasn't begun to type yet. Returns whether
--- there is such a window.
function M.paste_first(lines)
  if not open then
    return false
  end
  open.paste_first(vim.split(util.without_last_break(table.concat(lines, '\n')), '\n', { plain = true }))
  return true
end

function M.takes_paste()
  return open ~= nil and open.is_here()
end

--- Whether Neovim is just about to close a window with `:quit!`.
function M.is_forced_quit()
  if not last_command.text or vim.uv.hrtime() - last_command.at > 200000000 then
    return false
  end
  local ok, parsed = pcall(vim.api.nvim_parse_cmd, last_command.text, {})
  return ok and parsed.cmd == 'quit' and parsed.bang == true
end

--- Takes the value of the open window, if there is one, because Neovim is about to end.
function M.settle()
  local window = open
  if window then
    window.take_now()
    vim.schedule(window.close)
  end
end

return M
