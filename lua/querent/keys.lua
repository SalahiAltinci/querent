--- The keys of each place, and the window that explains them.
local config = require('querent.config')

local M = {}

--- In the order in which the help shows them: name, what it does, the command that does the same.
M.places = {
  sql = {
    title = 'SQL with a connection',
    { 'run', 'Run the statement under the cursor, or the selection', 'run' },
    { 'run_typing', 'While typing: run the statement at the cursor' },
    { 'run_always', 'Run the statement, also while typing, if the terminal sends this key' },
    { 'run_file', 'Run the whole file, one statement after the other', 'file' },
    { 'format', 'Format the statement, or the selection' },
    { 'format_always', 'The same, also while typing' },
    { 'cancel', 'Cancel what is running', 'cancel' },
    { 'connection', 'Use another connection for this file', 'connect' },
    { 'next', 'Go to the next tab', 'next' },
    { 'previous', 'Go to the previous tab', 'previous' },
    { 'tabs', 'Pick a tab from a list; 3gb goes to the third', 'tabs' },
    { 'close', 'Close this tab', 'close' },
    { 'history', 'Show what has run before, and put one of it here', 'history' },
    { 'table', 'Show the table under the cursor at the left' },
    { 'history_always', 'Show what has run before, also while typing' },
    { 'table_always', 'Show the table at the left, also while typing' },
    { 'help', 'Show these keys', 'keys' },
    extra = {
      { ':id  ?  $1', 'Parameters in a statement. Running it asks for their values' },
      { 'K', 'Show how the table under the cursor is built' },
      { 'Tab, Enter', 'While typing: take from the list. The arrows go through it' },
      { 'Ctrl-W j', 'Go down to the results. Ctrl-W k comes back' },
      { 'Ctrl-W h', 'Go to the connections at the left. Ctrl-W l comes back' },
      { ':Querent', 'Show or hide all connections' },
      { ':Querent format', 'Format the whole file, or the lines of a range' },
      { ':Querent commit', 'Keep the changes of an open transaction' },
      { ':Querent rollback', 'Undo them' },
    },
  },
  results = {
    title = 'Results',
    { 'open', 'Show the whole value under the cursor' },
    { 'record', 'Show the whole row, with a line for each column' },
    { 'follow', 'Go to the row that a foreign key points to. On a primary key, to those that point here' },
    { 'back', 'Go back to the result from which you came' },
    { 'next_cell', 'Go to the next column' },
    { 'previous_cell', 'Go to the previous column' },
    { 'sort', 'Sort by this column: up, down, and as it was. So does a click on its name' },
    { 'filter', 'Show only some rows: write a condition. Up brings back earlier ones' },
    { 'all_rows', 'Take the filter away, and show all rows again' },
    { 'edit', 'Change the value, at the letter under the cursor' },
    { 'save', 'Show all changes as SQL, and save them after a yes. So does `:w`' },
    { 'replace', 'Write a new value', most = 2 },
    { 'append', 'Change it, behind that letter' },
    { 'append_end', 'Change it, at its end' },
    { 'select_down', 'Select this row and the next ones. `V` and dragging do it too' },
    { 'select_up', 'The same upwards' },
    { 'replace_rows', 'In a selection: write a new value into this column of all rows' },
    { 'paste', 'Put in what was copied. In a selection: into all these rows' },
    { 'null', 'Set it to null. In a selection: in all these rows' },
    { 'new_row', 'Add a row, and write its first value' },
    { 'copy_to_new', 'Add a row like this one' },
    { 'delete_row', 'Delete the row, or don\'t any more' },
    { 'delete_rows', 'In a selection: delete these rows' },
    { 'undo', 'Undo a change that isn\'t saved' },
    { 'redo', 'Do it again' },
    { 'revert', 'Take back all changes of the row, or of the selected ones' },
    { 'again', 'Repeat the last change here: the same value, null, or a deleted row' },
    { 'copy_cell', 'Copy the value under the cursor', 'copy cell' },
    { 'copy_row', 'Copy the row as CSV', 'copy row' },
    { 'copy_selection', 'In a selection: copy these rows as CSV, or the marked text of one value' },
    { 'copy', 'Copy rows as CSV, JSON or insert. In a selection: these rows', 'copy' },
    { 'more', 'Get more rows, when there are more', 'more' },
    { 'messages', 'Show what the database has said', 'messages' },
    { 'history', 'Show what has run before, and put one of it into the file', 'history' },
    { 'next', 'Go to the next tab, a newer result' },
    { 'previous', 'Go to the previous tab, an older result' },
    { 'tabs', 'Pick a result from a list; 3gb goes to the third' },
    { 'keep', 'Keep this tab, so that new results don\'t replace it', 'keep' },
    { 'close', 'Close this tab' },
    { 'cancel', 'Cancel what is running', 'cancel' },
    { 'hide', 'Hide the results. `:Querent results` brings them back' },
    { 'help', 'Show these keys' },
    extra = {
      { ':e!', 'Take back all changes, after a question' },
      { '/', 'Search in the rows. In results of over 5,000 rows only in those you have seen' },
      { 'G, gg', 'Go to the last row, to the first' },
      { 'Ctrl-W k', 'Go up to the SQL. Ctrl-W h goes to the connections' },
    },
  },
  --- The window with one row. Keys that do the same in the table are those of the table.
  record = {
    title = 'One row',
    { 'next_row', 'Go to the next row' },
    { 'previous_row', 'Go to the previous row' },
    { 'search', 'Find a column by a part of its name' },
    { 'open', 'Show the whole value' },
    { 'edit', 'Change the value, at the letter under the cursor' },
    { 'save', 'Show all changes as SQL, and save them after a yes. So does `:w`' },
    { 'replace', 'Write a new value', most = 2 },
    { 'append', 'Change it, behind that letter' },
    { 'append_end', 'Change it, at its end' },
    { 'paste', 'Put in what was copied' },
    { 'null', 'Set it to null' },
    { 'new_row', 'Add a row, and write its first value' },
    { 'copy_to_new', 'Add a row like this one' },
    { 'delete_row', 'Delete the row, or don\'t any more' },
    { 'undo', 'Undo a change that isn\'t saved' },
    { 'redo', 'Do it again' },
    { 'revert', 'Take back all changes of the row' },
    { 'again', 'Repeat the last change here' },
    { 'copy_cell', 'Copy the value' },
    { 'copy_row', 'Copy the row as CSV' },
    { 'copy', 'Copy the row, or all of them, as CSV, JSON or insert' },
    { 'copy_selection', 'In a selection: copy the marked text' },
    { 'follow', 'Go to the row that a foreign key points to, or to those that point here' },
    { 'next_cell', 'Go to the next column, and behind the last one to the next row' },
    { 'previous_cell', 'Go to the previous one' },
    { 'leave', 'Close this window' },
    { 'help', 'Show these keys' },
    extra = {
      { 'j, k, gg, G', 'Go down, up, to the first column, to the last' },
      { 'n, N', 'Go to the next column with what you have typed in its name, or back' },
    },
  },
  sidebar = {
    title = 'Connections',
    { 'open', 'Open or close what is under the cursor, or show the SQL of a function' },
    { 'expand', 'Open it' },
    { 'collapse', 'Close it, or go to what it is in' },
    { 'console', 'Write SQL for this connection, in a file that is kept', 'console' },
    { 'new_console', 'List such files of this connection, or make another one', 'console' },
    { 'history', 'Show what has run on this connection' },
    { 'use', 'Use this connection for the SQL file next to this window' },
    { 'rows', 'Show the first rows of a table or view' },
    { 'definition', 'Show the SQL that creates something' },
    { 'search', 'Find a table, view or function by its name', 'find' },
    { 'refresh', 'Ask the database again', 'refresh' },
    { 'add', 'Add a connection', 'add' },
    { 'edit', 'Change a connection', 'edit' },
    { 'rename', 'Give a connection another name, or a console', 'rename' },
    { 'test', 'Test a connection', 'test' },
    { 'remove', 'Delete a connection, or a console', 'remove' },
    { 'hide', 'Hide this window. `:Querent` brings it back' },
    { 'help', 'Show these keys' },
    extra = {
      { 'double click', 'Show the rows of a table, or open what is there' },
      { 'Ctrl-W l', 'Go to the window at the right. Ctrl-W h comes back' },
    },
  },
}

--- The keys for something, as a list.
function M.of(place, name)
  local key = config.options.keys[place][name]
  if key == nil and place == 'record' then
    key = config.options.keys.results[name]
  end
  if not key then
    return {}
  end
  return type(key) == 'table' and key or { key }
end

local NAMES = {
  ['<CR>'] = 'Enter',
  ['<C-CR>'] = 'Ctrl-Enter',
  ['<Tab>'] = 'Tab',
  ['<S-Tab>'] = 'Shift-Tab',
  ['<2-LeftRelease>'] = 'double click',
  ['<D-M-l>'] = 'Cmd-Alt-L',
  ['<S-Down>'] = 'Shift-Down',
  ['<S-Up>'] = 'Shift-Up',
  ['<BS>'] = 'Backspace',
  ['<Esc>'] = 'Esc',
}

function M.readable(key)
  -- One key with Cmd. With another modifier as well, it has a name above.
  local letter = key:match('^<D%-(%w+)>$')
  if letter then
    return 'Cmd-' .. (letter == 'CR' and 'Enter' or letter:upper())
  end
  return NAMES[key]
    or key:gsub('<CR>', ' Enter'):gsub('<C%-(.)>', function(letter)
      return 'Ctrl-' .. letter:upper()
    end)
end

--- The first key for something, for a hint. Nothing if it has none.
function M.first(place, name)
  local key = M.of(place, name)[1]
  return key and M.readable(key)
end

--- Whether the user, or a plugin of theirs, has a mapping there. Neovim's own don't count.
local function is_taken(buffer, mode, key)
  local mapping = vim.api.nvim_buf_call(buffer, function()
    return vim.fn.maparg(key, mode, false, true)
  end)
  if vim.tbl_isempty(mapping) then
    return false
  end
  return not (mapping.desc or ''):find('^Querent: ')
end

--- What is mapped in a buffer as a part of a sequence, by the buffer and the keys.
local sequences = {}

--- Whether the next key of a sequence is awaited at this moment.
local is_reading = false

--- Ends the wait for the rest of a sequence, because the selection that it was for has ended. Otherwise
--- it would take the next key, however late that comes and whatever it is for.
function M.stop_reading()
  if is_reading then
    vim.api.nvim_feedkeys(require('querent.util').WAKE, 'ni', false)
  end
end

--- Reads the rest of keys such as `yc` after their first letter. Neovim's own way waits for a second,
--- then takes the first letter alone, and gives a letter that doesn't belong to it to the table. Here
--- nothing depends on the time, and what doesn't belong together does nothing and says what does.
local function read_sequence(first, list, explain)
  local util = require('querent.util')
  local typed = first
  local mode = vim.fn.mode()
  util.clear_message()
  while true do
    is_reading = true
    local ok, key = pcall(vim.fn.getcharstr, -1, { cursor = 'keep' })
    is_reading = false
    if key == util.WAKE then
      -- What is typed right behind the end of the selection is ignored already.
      return
    elseif vim.fn.mode() ~= mode then
      -- The rows have changed, and the selection that this was for has ended.
      util.swallow()
      return
    elseif not ok or key == vim.keycode('<Esc>') or key == vim.keycode('<C-c>') then
      return
    elseif key:byte() == 0x80 then
      -- The mouse, or an arrow. In front of what was typed behind it.
      vim.api.nvim_feedkeys(key, 'mi', false)
      return
    end
    typed = typed .. key
    if list[typed] then
      list[typed]()
      return
    end
    local goes_on = vim.iter(vim.tbl_keys(list)):any(function(other)
      return vim.startswith(other, typed)
    end)
    if not goes_on then
      util.say(explain())
      util.swallow()
      return
    end
  end
end

--- What `g` begins in Neovim that is of use in a window of Querent's: only ways to move, and nothing
--- that changes a text or opens something.
local MOVES = { 'gg', 'gj', 'gk', 'g0', 'g^', 'g$', 'g_', 'gm', 'gM', 'ge', 'gE', 'gv', 'gt', 'gT' }

--- Maps the keys of a place. `actions` has a function for each name. In a buffer that belongs to
--- the user their mappings win. In Querent's own ones, keys of two letters are read by
--- `read_sequence`. `explain` has a function for their first letters that says what can follow, and
--- `more` has other keys of this kind.
function M.map(buffer, place, actions, is_users, explain, more)
  explain = explain or {}
  sequences[buffer] = {}
  local by_first = { n = {}, x = {} }
  local function belongs(mode, key, work)
    local first = key:sub(1, 1)
    by_first[mode][first] = by_first[mode][first] or {}
    by_first[mode][first][key] = work
  end
  for _, entry in ipairs(M.places[place]) do
    local name, text = entry[1], entry[2]
    local action = actions[name]
    for _, key in ipairs(action and M.of(place, name) or {}) do
      for mode, work in pairs(type(action) == 'table' and action or { n = action }) do
        if #key > 1 and explain[key:sub(1, 1)] then
          belongs(mode, key, work)
          sequences[buffer][key] = true
        elseif not (is_users and is_taken(buffer, mode, key)) then
          vim.keymap.set(mode, key, work, {
            buffer = buffer,
            nowait = not is_users,
            silent = true,
            desc = 'Querent: ' .. text,
          })
        end
      end
    end
  end
  for mode, firsts in pairs(by_first) do
    if explain.g and firsts.g then
      for _, key in ipairs(MOVES) do
        belongs(mode, key, function()
          local count = vim.v.count > 0 and tostring(vim.v.count) or ''
          vim.api.nvim_feedkeys(count .. key, 'ni', false)
        end)
      end
    end
    for key, work in pairs(mode == 'n' and more or {}) do
      belongs(mode, key, work)
    end
    local alone = vim.tbl_map(function(mapping)
      return mapping.lhs
    end, vim.api.nvim_buf_get_keymap(buffer, mode))
    for first, list in pairs(firsts) do
      -- Somebody can have given this letter alone to something.
      if not vim.list_contains(alone, first) then
        vim.keymap.set(mode, first, function()
          read_sequence(first, list, explain[first])
        end, { buffer = buffer, nowait = true, silent = true, desc = 'Querent: ' .. first .. ' ...' })
      end
    end
  end
end

--- Makes `c` say what writes a new value, where the user hasn't given it to something. What is typed
--- right behind it does nothing.
function M.explain_c(buffer)
  for _, mapping in ipairs(vim.api.nvim_buf_get_keymap(buffer, 'n')) do
    if mapping.lhs == 'c' then
      return
    end
  end
  vim.keymap.set('n', 'c', function()
    local util = require('querent.util')
    local key = M.first('results', 'replace')
    util.clear_message()
    util.say(key and ('`%s` writes a new value'):format(key) or 'this key does nothing here')
    util.swallow()
  end, { buffer = buffer, nowait = true, silent = true, desc = 'Querent: Say what writes a new value' })
end

--- Takes the keys away again.
function M.unmap(buffer)
  for _, mode in ipairs({ 'n', 'x', 'i' }) do
    for _, mapping in ipairs(vim.api.nvim_buf_get_keymap(buffer, mode)) do
      if (mapping.desc or ''):find('^Querent: ') then
        vim.keymap.del(mode, mapping.lhs, { buffer = buffer })
      end
    end
  end
end

--- Opens the window with all keys of a place. `without` are names that are of no use there now, and
--- `texts` say of others what they do there.
function M.help(place, without, texts)
  local function of_use(list)
    return vim.iter(ipairs(list)):map(function(_, entry)
      return not vim.list_contains(without or {}, entry[1]) and entry or nil
    end):totable()
  end
  local buffer = vim.api.nvim_get_current_buf()
  local entries = M.places[place]
  -- A file without a connection has none of these keys yet.
  local has_keys = place ~= 'sql' or vim.b[buffer].querent ~= nil
  local rows = {}
  for _, entry in ipairs(of_use(entries)) do
    local keys = {}
    for index, key in ipairs(M.of(place, entry[1])) do
      if index > (entry.most or 99) then
        break
      end
      local mapping = vim.fn.maparg(key, 'n', false, true)
      for _, mode in ipairs({ 'x', 'i' }) do
        if vim.tbl_isempty(mapping) then
          mapping = vim.fn.maparg(key, mode, false, true)
        end
      end
      -- Otherwise the user has a mapping of their own here.
      if not has_keys or (sequences[buffer] or {})[key] or (mapping.desc or ''):find('^Querent: ') then
        table.insert(keys, M.readable(key))
      end
    end
    local command = entry[3] and ':Querent ' .. entry[3] or ''
    table.insert(rows, { table.concat(keys, ', '), (texts or {})[entry[1]] or entry[2], command })
  end
  for _, entry in ipairs(of_use(entries.extra or {})) do
    table.insert(rows, { entry[1], entry[2], '' })
  end
  local util = require('querent.util')
  local widths = { 0, 0 }
  for _, row in ipairs(rows) do
    widths[1] = math.max(widths[1], util.width(row[1]))
    widths[2] = math.max(widths[2], util.width(row[2]))
  end
  local with_commands = widths[1] + widths[2] + 28 < vim.o.columns
  local lines, marks = {}, {}
  local room = math.max(20, math.floor(vim.o.columns * 0.9) - widths[1] - 6)
  for _, row in ipairs(rows) do
    for index, part in ipairs(util.wrap(row[2], room)) do
      -- What doesn't fit goes on below the text, and not below the keys.
      local name = index == 1 and row[1] or ''
      local text = (' %s%s  %s'):format(name, (' '):rep(widths[1] - util.width(name)), part)
      local its = { { 1, 1 + #name, 'QuerentKey' } }
      if index == 1 and with_commands and row[3] ~= '' then
        text = text .. (' '):rep(widths[1] + widths[2] + 5 - util.width(text))
        table.insert(its, { #text, #text + #row[3], 'QuerentDim' })
        text = text .. row[3]
      end
      table.insert(lines, text)
      marks[#lines] = its
    end
  end
  require('querent.float').show({
    title = entries.title,
    lines = lines,
    marks = marks,
    footer = 'q closes, :help querent has more',
    scrolls = 'j and k scroll, q closes, :help querent has more',
    back = buffer,
  })
end

return M
