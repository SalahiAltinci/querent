--- The keys of each place, and the window that explains them.
local config = require('querent.config')

local M = {}

--- In the order in which the help shows them: name, what it does, the command that does the same.
M.places = {
  sql = {
    title = 'SQL with a connection',
    { 'run', 'Run the statement under the cursor, or the selection', 'run' },
    { 'run_file', 'Run the whole file, one statement after the other', 'file' },
    { 'run_always', 'The same, also while typing, if the terminal sends it' },
    { 'run_typing', 'While typing: run the statement' },
    { 'cancel', 'Cancel what is running', 'cancel' },
    { 'connection', 'Use another connection for this file', 'connect' },
    { 'next', 'Go to the next tab', 'next' },
    { 'previous', 'Go to the previous tab', 'previous' },
    { 'tabs', 'Pick a tab from a list; 3gb goes to the third', 'tabs' },
    { 'close', 'Close this tab', 'close' },
    { 'history', 'Show what has run before, and put one of it here', 'history' },
    { 'table', 'Show the table under the cursor at the left' },
    { 'help', 'Show these keys', 'keys' },
    extra = {
      { 'K', 'Show how the table under the cursor is built' },
      { 'Tab, Enter', 'While typing: take from the list. The arrows go through it' },
      { 'Ctrl-W j', 'Go down to the results. Ctrl-W k comes back' },
      { 'Ctrl-W h', 'Go to the connections at the left. Ctrl-W l comes back' },
      { ':Querent', 'Show or hide all connections' },
      { ':Querent commit', 'Keep the changes of an open transaction' },
      { ':Querent rollback', 'Undo them' },
    },
  },
  results = {
    title = 'Results',
    { 'open', 'Show the whole value under the cursor' },
    { 'next_cell', 'Go to the next column' },
    { 'previous_cell', 'Go to the previous column' },
    { 'edit', 'Change the value, at the letter under the cursor' },
    { ':w', 'Show all changes as SQL, and save them after a yes', is_key = true },
    { 'append', 'Change it, behind that letter' },
    { 'append_end', 'Change it, at its end' },
    { 'replace', 'Write a new value. In a selection: into all these rows', most = 3 },
    { 'paste', 'Put in what was copied. In a selection: into all these rows' },
    { 'null', 'Set it to null. In a selection: in all these rows' },
    { 'new_row', 'Add a row, and write its first value' },
    { 'copy_to_new', 'Add a row like this one' },
    { 'delete_row', 'Delete the row, or don\'t any more' },
    { 'delete_rows', 'In a selection: delete these rows' },
    { 'undo', 'Undo a change that isn\'t saved' },
    { 'redo', 'Do it again' },
    { 'revert', 'Take back all changes of the row, or of the selected ones' },
    { 'copy_cell', 'Copy the value under the cursor', 'copy cell' },
    { 'copy_row', 'Copy the row as CSV', 'copy row' },
    { 'copy_selection', 'In a selection: copy these rows as CSV, or the marked text of one value' },
    { 'copy', 'Copy rows as CSV, JSON or insert. In a selection: these rows', 'copy' },
    { 'more', 'Get more rows, when there are more', 'more' },
    { 'messages', 'Show what the database has said', 'messages' },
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
  sidebar = {
    title = 'Connections',
    { 'open', 'Open or close what is under the cursor, or show the SQL of a function' },
    { 'expand', 'Open it' },
    { 'collapse', 'Close it, or go to what it is in' },
    { 'console', 'Write SQL for this connection, in a file that is kept', 'console' },
    { 'new_console', 'Make another such file, with a name', 'console' },
    { 'history', 'Show what has run on this connection' },
    { 'use', 'Use this connection for the SQL file next to this window' },
    { 'rows', 'Show the first rows of a table or view' },
    { 'definition', 'Show the SQL that creates something' },
    { 'search', 'Find a table, view or function by its name', 'find' },
    { 'refresh', 'Ask the database again', 'refresh' },
    { 'add', 'Add a connection', 'add' },
    { 'edit', 'Change a connection', 'edit' },
    { 'rename', 'Give a connection another name', 'rename' },
    { 'test', 'Test a connection', 'test' },
    { 'remove', 'Delete a connection', 'remove' },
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
  if name:sub(1, 1) == ':' then
    return {}
  end
  local key = config.options.keys[place][name]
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
}

function M.readable(key)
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

--- Maps the keys of a place. `actions` has a function for each name. In a buffer that belongs to
--- the user their mappings win.
function M.map(buffer, place, actions, is_users)
  local all = {}
  for _, entry in ipairs(M.places[place]) do
    vim.list_extend(all, actions[entry[1]] and M.of(place, entry[1]) or {})
  end
  --- Whether a longer key begins with this one, such as `cw` with `c`. Then Neovim has to wait.
  local function is_beginning(key)
    return vim.iter(all):any(function(other)
      return #other > #key and vim.startswith(other, key) and not vim.startswith(key, '<')
    end)
  end
  for _, entry in ipairs(M.places[place]) do
    local name, text = entry[1], entry[2]
    local action = actions[name]
    for _, key in ipairs(action and M.of(place, name) or {}) do
      for mode, work in pairs(type(action) == 'table' and action or { n = action }) do
        if not (is_users and is_taken(buffer, mode, key)) then
          vim.keymap.set(mode, key, work, {
            buffer = buffer,
            nowait = not is_users and not (mode == 'n' and is_beginning(key)),
            silent = true,
            desc = 'Querent: ' .. text,
          })
        end
      end
    end
  end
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

--- Opens the window with all keys of a place.
function M.help(place)
  local buffer = vim.api.nvim_get_current_buf()
  local entries = M.places[place]
  -- A file without a connection has none of these keys yet.
  local has_keys = place ~= 'sql' or vim.b[buffer].querent ~= nil
  local rows = {}
  for _, entry in ipairs(entries) do
    local keys = entry.is_key and { entry[1] } or {}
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
      if not has_keys or (mapping.desc or ''):find('^Querent: ') then
        table.insert(keys, M.readable(key))
      end
    end
    local command = entry[3] and ':Querent ' .. entry[3] or ''
    table.insert(rows, { table.concat(keys, ', '), entry[2], command })
  end
  for _, entry in ipairs(entries.extra or {}) do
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
  for index, row in ipairs(rows) do
    local text = (' %s%s  %s'):format(row[1], (' '):rep(widths[1] - util.width(row[1])), row[2])
    marks[index] = { { 1, 1 + #row[1], 'QuerentKey' } }
    if with_commands and row[3] ~= '' then
      text = text .. (' '):rep(widths[1] + widths[2] + 5 - util.width(text))
      table.insert(marks[index], { #text, #text + #row[3], 'QuerentDim' })
      text = text .. row[3]
    end
    lines[index] = text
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
