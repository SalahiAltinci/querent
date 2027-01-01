--- One row of a result from top to bottom, with a line for each column.
---
--- The window decides nothing by itself: it shows the row in which the cursor of the table is, and the
--- line of its own cursor is the column of the other one. So whatever works on the value under the
--- cursor of the table works here too, with the same keys and the same code. `results.lua` calls
--- `M.update` when something has changed there, and `M.place` to find out where somebody types.
local async = require('querent.async')
local cell = require('querent.cell')
local client = require('querent.client')
local edit = require('querent.edit')
local float = require('querent.float')
local grid = require('querent.grid')
local keys = require('querent.keys')
local picker = require('querent.picker')
local util = require('querent.util')

local M = {}

local marks = vim.api.nvim_create_namespace('querent.record')

--- How wide the values are: as much of a long one as is of use in a line, room to type where all are
--- short, and what a long one gets before the names and types have to be shortened.
local LONG, SHORT, LEAST = 100, 40, 30

--- The window, while there is one:
---
--- - `window`, `buffer`
--- - `from`: the window with the table, and `tab`: the result in it
--- - `row`, `column`: what was shown last, and `text`: all of it
--- - `found`: the columns that the last search has found
--- - `names`, `room`: how wide the names and the values are, and `starts`: how many bytes are before
---   the value of a column
local open

local function results()
  return require('querent.results')
end

--- The foreign key of a column. One of this column alone says more than one of several.
local function key_of(relation, source)
  local found
  for _, key in ipairs(relation.foreignKeys or {}) do
    if vim.list_contains(key.columns, source.column) and (not found or #key.columns < #found.columns) then
      found = key
    end
  end
  return found
end

--- Where a foreign key leads, as a text. Of a key of several columns only the table.
local function target_of(key, source)
  return key
    and (key.targetSchema ~= source.schema and key.targetSchema .. '.' or '')
      .. key.targetRelation
      .. (#key.columns == 1 and '.' .. key.targetColumns[1] or '')
end

--- What is known of the table from which a column is.
local function relation_of(tab, source)
  return source and tab.relations and tab.relations[source.schema .. '\0' .. source.relation] or nil
end

--- What is known of the tables from which the columns are, by column: whether it belongs to the primary
--- key, and where a foreign key leads.
local function keys_of(tab)
  local found = {}
  for column, its in ipairs(tab.origin and tab.origin.columns or {}) do
    local source = its.source
    local relation = relation_of(tab, source)
    if relation then
      found[column] = {
        is_key = relation.primaryKey ~= nil and vim.list_contains(relation.primaryKey.columns, source.column),
        target = target_of(key_of(relation, source), source),
      }
    end
  end
  return found
end

--- Asks for the tables of the columns, once for each result. What is still missing isn't shown.
local function learn(tab)
  if tab.relations or not tab.origin then
    return
  end
  tab.relations = {}
  async.go(function()
    for _, its in ipairs(tab.origin.columns) do
      local source = its.source
      local name = source and source.schema .. '\0' .. source.relation
      if name and tab.relations[name] == nil then
        tab.relations[name] = false
        local answer = client.request('querent/relation', {
          connection = tab.connection,
          schema = source.schema,
          name = source.relation,
        }, { quiet = true })
        tab.relations[name] = answer and answer.relation and util.without_null(answer.relation) or false
      end
    end
    M.update(tab)
    if not tab.closed then
      results().show_info(tab)
    end
  end)
end

--- The table to which a foreign key of this column leads, or nothing as long as nobody knows.
function M.target(tab, column)
  learn(tab)
  local its = tab.origin and tab.origin.columns[column]
  local relation = its and relation_of(tab, its.source)
  local key = relation and key_of(relation, its.source)
  return key and key.targetRelation or nil
end

--- What stands behind a value.
local function parts_of(about, its)
  local parts = { { require('querent.sidebar').short_type(about.type), 'QuerentDim' } }
  if its and its.is_key then
    table.insert(parts, { ' key', 'QuerentKey' })
  end
  if its and its.target then
    table.insert(parts, { ' → ' .. its.target, 'QuerentKey' })
  end
  return parts
end

local function width_of(parts)
  local width = 0
  for _, part in ipairs(parts) do
    width = width + util.width(part[1])
  end
  return width
end

--- Decides how wide everything is. Returns the width of it all, where the types begin, and how wide they
--- are.
local function arrange(its, kinds)
  local tab = its.tab
  local names, types, longest = 0, 0, 0
  for column, about in ipairs(tab.grid.columns) do
    names = math.max(names, util.width(util.one_line(about.name)))
    types = math.max(types, width_of(kinds[column]))
    longest = math.max(longest, tab.grid.widths[column] < tab.grid.limit and tab.grid.widths[column] or LONG)
  end
  -- A margin at both sides, the line behind the name, and a gap before the type.
  local between = 1 + util.width(grid.SEPARATOR) + 2 + 1
  local room = math.max(30, vim.o.columns - 4) - between
  local values = math.max(math.min(longest, LEAST), math.min(math.max(longest, SHORT), room - names - types))
  types = math.min(types, math.max(12, room - names - values))
  names = math.min(names, math.max(12, room - types - values))
  values = math.max(10, math.min(values, room - names - types))
  its.names, its.room = names, values
  return names + values + types + between, names + values + between - 1, types
end

--- Why the row can't be saved, as the table says it below the row, in lines that fit here.
local function problem_lines(problem, width)
  local lines = {}
  for _, line in ipairs(problem and problem.lines or {}) do
    for index, part in ipairs(util.wrap(line, width - 6)) do
      table.insert(lines, { { (index > 1 and '     ' or '') .. part, 'QuerentError' } })
    end
  end
  return lines
end

--- What the keys do. Those with a high number go first where there is no room. `leads`: the value under
--- the cursor has a foreign key.
local function hints(tab, leads)
  local list = {}
  local function add(name, text, rank)
    local key = keys.first('record', name)
    if key then
      table.insert(list, { key .. ' ' .. text, rank })
    end
  end
  add('next_row', 'next row', 2)
  add('previous_row', 'previous', 3)
  if leads then
    add('follow', 'goes there', 5)
  end
  if tab.unsaved > 0 then
    add('save', 'saves', 4)
    add('undo', 'undoes', 6)
  else
    add('open', 'whole value', 6)
    if edit.is_editable(tab) then
      add('edit', 'changes', 4)
    end
    add('copy_cell', 'copies', 7)
  end
  add('help', 'keys', 5)
  add('leave', 'closes', 1)
  return list
end

--- The row and its connection, for the border.
local function title_of(tab, row, width)
  local name = tab.origin and tab.origin.table and tab.origin.table.relation or tab.table and tab.table.name or tab.title
  local text = row > tab.count and 'New row' or ('Row %s of %s%s'):format(util.count(row), tab.truncated and 'the first ' or '', util.count(tab.count))
  if tab.edits and tab.edits.deleted[row] then
    text = text .. ', deleted'
  end
  local parts = tab.production and { { (' PRODUCTION %s '):format(tab.connection), 'QuerentProduction' } } or {}
  text = util.shorten(text .. ' · ' .. util.one_line(name), width - 4 - width_of(parts))
  table.insert(parts, { (' %s '):format(text), 'QuerentFloatTitle' })
  return parts
end

--- Writes the row into the window.
local function draw(its)
  local tab, row = its.tab, its.row
  local cells = results().cells(tab, row)
  local is_here = cells ~= nil or row > tab.count
  local shown, look = {}, nil
  if is_here then
    shown, look = edit.shown(tab, row, cells)
  end
  look = look or {}
  local known, kinds = keys_of(tab), {}
  for column, about in ipairs(tab.grid.columns) do
    kinds[column] = parts_of(about, known[column])
  end
  local width, at, room = arrange(its, kinds)
  local problem = tab.problems[row]
  local reasons = problem_lines(problem, math.min(width, vim.o.columns - 4))
  local place = float.place(width, #tab.grid.columns + #reasons)
  local lines, parts = {}, {}
  for column, about in ipairs(tab.grid.columns) do
    local name = util.shorten(util.one_line(about.name), its.names)
    local head = ' ' .. name .. (' '):rep(its.names - util.width(name))
    local value, _, group = '…', 1, 'QuerentDim'
    if is_here then
      value, _, group = grid.cell(shown[column], its.room, look.ends and look.ends[column])
    end
    local is_changed = look.changed and look.changed[column]
    local text = head .. (is_changed and grid.CHANGED or grid.SEPARATOR) .. value
    local start = #head + #grid.SEPARATOR
    parts[column] = { { #head + 1, #head + 1 + #'│', 'QuerentLine' } }
    if group == 'cut' then
      table.insert(parts[column], { #text - #'…', #text, 'QuerentDim' })
    elseif group then
      table.insert(parts[column], { start, #text, group })
    end
    if look.all then
      table.insert(parts[column], { start, #text, look.group })
    elseif is_changed or row > tab.count and edit.value(tab, row, column) ~= vim.NIL then
      table.insert(parts[column], { start - (is_changed and 1 or 0), #text, look.group })
    end
    its.starts[column] = start
    lines[column] = text
    local type_parts, left = {}, room
    for _, part in ipairs(kinds[column]) do
      local short = util.shorten(part[1], math.max(1, left))
      left = left - util.width(short)
      table.insert(type_parts, { short, part[2] })
      if left <= 0 then
        break
      end
    end
    kinds[column] = type_parts
  end

  -- A reason that is about no single value belongs to what has been changed, unless the row was to go.
  local below = problem and (problem.column or not look.all and look.changed and vim.iter(vim.fn.range(1, #lines)):find(function(column)
    return look.changed[column]
  end)) or 1
  local text = vim.inspect({ lines, parts, kinds, reasons, below })
  if text ~= its.text then
    its.text = text
    util.set_lines(its.buffer, 0, -1, lines)
    vim.bo[its.buffer].modified = false
    vim.api.nvim_buf_clear_namespace(its.buffer, marks, 0, -1)
    for column, list in ipairs(parts) do
      for _, part in ipairs(list) do
        vim.api.nvim_buf_set_extmark(its.buffer, marks, column - 1, part[1], { end_col = part[2], hl_group = part[3] })
      end
      vim.api.nvim_buf_set_extmark(its.buffer, marks, column - 1, 0, { virt_text = kinds[column], virt_text_win_col = at })
    end
    if #reasons > 0 then
      vim.api.nvim_buf_set_extmark(its.buffer, marks, below - 1, 0, { virt_lines = reasons })
    end
  end
  -- Below all others, and above the names at the top of the table.
  place.zindex = 40
  place.title, place.title_pos = title_of(tab, row, place.width), 'left'
  local ways = tab.editing and tab.editing.ways or hints(tab, known[its.column] and known[its.column].target)
  place.footer, place.footer_pos = (' %s '):format(cell.ways_in(ways or { { '', 1 } }, place.width - 4)), 'left'
  return place
end

--- The result whose row a buffer shows.
function M.tab_in(buffer)
  return open and open.buffer == buffer and open.tab or nil
end

--- Closes the window. The cursor goes back to the table.
function M.close()
  local its = open
  open = nil
  if not its then
    return
  end
  local was_here = vim.api.nvim_get_current_win() == its.window
  pcall(vim.api.nvim_win_close, its.window, true)
  if was_here and vim.api.nvim_win_is_valid(its.from) then
    vim.api.nvim_set_current_win(its.from)
  end
end

--- Another result has taken the place of this one. What somebody types on was meant for a row that
--- isn't on the screen any more.
local function give_up()
  local was_here = vim.api.nvim_get_current_win() == open.window
  M.close()
  if was_here then
    util.swallow()
  end
end

--- Shows the row in which the cursor of the table is now, as it is now. Called whenever something has
--- changed in a result.
function M.update(tab)
  local its = open
  if not its or not its.window then
    return
  elseif not vim.api.nvim_win_is_valid(its.window) or not vim.api.nvim_win_is_valid(its.from) then
    M.close()
    return
  end
  local now = results().tab_of(vim.api.nvim_win_get_buf(its.from))
  if now ~= its.tab then
    -- The rows of the same statement, which has run again, are still what somebody is looking at.
    if not now or now.kind ~= 'rows' or now.sql ~= its.tab.sql or #now.columns ~= #its.tab.columns then
      give_up()
      return
    end
    its.tab = now
  elseif tab ~= now then
    return
  end
  tab = now
  local rows = tab.count + edit.new_rows(tab)
  if rows == 0 then
    give_up()
    return
  end
  local row = vim.api.nvim_win_get_cursor(its.from)[1] - results().line_of(0)
  local before = its.row
  its.row = math.max(1, math.min(row, rows))
  its.column = math.min((tab.at[its.from] or tab.at.last or { column = 1 }).column, #tab.grid.columns)
  learn(tab)
  vim.api.nvim_win_set_config(its.window, draw(its))
  local cursor = vim.api.nvim_win_get_cursor(its.window)
  if cursor[1] ~= its.column or before ~= its.row then
    vim.api.nvim_win_set_cursor(its.window, { its.column, its.starts[its.column] })
  end
end

--- Where the value under the cursor is on the screen, for whoever wants to change it. `place` says where
--- it is in the table, and that stays so unless the cursor is in this window.
function M.place(place)
  if not open or open.tab ~= place.tab or vim.api.nvim_get_current_win() ~= open.window then
    return place
  end
  local start = open.starts[place.column]
  local cursor = vim.api.nvim_win_get_cursor(open.window)
  local before = cursor[1] == place.column and vim.api.nvim_get_current_line():sub(start + 1, cursor[2]) or ''
  return vim.tbl_extend('force', place, {
    window = open.window,
    line = place.column,
    byte = start + 1,
    width = open.room,
    letters = vim.fn.strchars(before),
  })
end

--- Goes to another row. The table goes there, and this window follows it.
local function step(by)
  local its = open
  local rows = its.tab.count + edit.new_rows(its.tab)
  local row = math.max(1, math.min(its.row + by, rows))
  util.clear_message()
  if row ~= its.row then
    results().go_to_cell(its.tab, row, its.column, its.from)
  else
    util.say(by < 0 and 'this is the first row' or its.tab.truncated and 'this is the last row that was read' or 'this is the last row')
  end
end

--- Lets the user type a part of the name of a column, and goes there. Neovim's own search would find only
--- what fits on the screen of a long name.
local function search()
  local its = open
  local items = {}
  local widest = 0
  for _, about in ipairs(its.tab.grid.columns) do
    widest = math.max(widest, util.width(util.one_line(about.name)))
  end
  for column, about in ipairs(its.tab.grid.columns) do
    local name = util.one_line(about.name)
    items[column] = {
      text = name,
      column = column,
      parts = { { name .. (' '):rep(widest - util.width(name)) }, { '  ' .. require('querent.sidebar').short_type(about.type), 'QuerentDim' } },
    }
  end
  picker.pick({ title = 'Columns', items = items, selected = its.column, nothing = 'No column has this name.' }, function(item, found)
    if item and open == its then
      its.found = vim.tbl_map(function(other)
        return other.column
      end, found)
      table.sort(its.found)
      results().go_to_cell(its.tab, its.row, item.column, its.from)
    end
  end)
end

--- Goes to the next column that the last search has found, or to the one before, and around the end.
local function search_on(by)
  local its = open
  util.clear_message()
  if not its.found then
    local key = keys.first('record', 'search')
    util.say(key and ('%s finds a column first'):format(key) or 'nothing was searched here')
    return
  end
  local at = its.column
  for _ = 1, vim.v.count1 do
    local next_one
    for index = 1, #its.found do
      local column = its.found[by > 0 and index or #its.found + 1 - index]
      if (column - at) * by > 0 then
        next_one = column
        break
      end
    end
    at = next_one or its.found[by > 0 and 1 or #its.found]
  end
  if at == its.column then
    util.say('this is the only column that was found')
  end
  results().go_to_cell(its.tab, its.row, at, its.from)
end

--- Makes the table the window where somebody was before. That is where Neovim goes when this one
--- closes, in whatever way, and from here with `Ctrl-W` and a direction. Without this it is the file with
--- the SQL once another window was open over this one, and there `dd` deletes a line.
local function come_from_table(its)
  -- A new window shows this buffer for a moment, before it gets its own.
  if open ~= its or vim.api.nvim_get_current_win() ~= its.window or not vim.api.nvim_win_is_valid(its.from) then
    return
  elseif vim.fn.win_getid(vim.fn.winnr('#')) == its.from then
    return
  end
  for _, window in ipairs({ its.from, its.window }) do
    vim.cmd(('noautocmd call win_gotoid(%d)'):format(window))
  end
end

--- Shows the row under the cursor of the table.
function M.open()
  local place = results().place(true)
  if not place then
    return
  elseif not place.row then
    util.say('there is no row here')
    return
  end
  M.close()
  local tab = place.tab
  local buffer = vim.api.nvim_create_buf(false, true)
  vim.bo[buffer].bufhidden = 'wipe'
  vim.bo[buffer].undolevels = -1
  -- So that `:w` means the same here as in the table.
  vim.bo[buffer].buftype = 'acwrite'
  pcall(vim.api.nvim_buf_set_name, buffer, ('querent://row/%d'):format(buffer))
  open = { buffer = buffer, from = place.window, tab = tab, row = place.row, column = place.column, starts = {} }
  local its = open
  learn(tab)
  its.window = vim.api.nvim_open_win(buffer, true, draw(its))
  vim.w[its.window].querent = 'record'
  util.plain_window(its.window, { scrolloff = 0 })
  vim.wo[its.window].winhighlight = util.FLOAT
  vim.api.nvim_win_set_cursor(its.window, { its.column, its.starts[its.column] })

  -- What the keys do in the table. There, most of those for a selection are about its rows.
  local actions = {}
  for name, action in pairs(tab.actions) do
    actions[name] = type(action) == 'table' and { n = action.n } or action
  end
  actions.copy_selection = tab.actions.copy_selection
  actions.copy.x = tab.actions.copy_selection.x
  for key, by in pairs({ n = 1, N = -1 }) do
    vim.keymap.set('n', key, function()
      search_on(by)
    end, { buffer = buffer, nowait = true, desc = 'Querent: Go to another column that was found' })
  end
  keys.map(
    buffer,
    'record',
    vim.tbl_extend('force', actions, {
      next_row = function()
        step(vim.v.count1)
      end,
      previous_row = function()
        step(-vim.v.count1)
      end,
      search = search,
      save = function()
        async.go(edit.save, its.tab)
      end,
      leave = function()
        M.close()
        util.swallow_q()
      end,
      help = function()
        keys.help('record')
      end,
    }),
    false,
    vim.tbl_extend('force', tab.explains, {
      g = function()
        local parts = {}
        for _, its in ipairs({ { 'follow', 'follows a foreign key' }, { 'null', 'sets null' }, { 'help', 'shows all keys' } }) do
          local key = keys.first('record', its[1])
          table.insert(parts, key and key .. ' ' .. its[2])
        end
        return table.concat(parts, ', ')
      end,
    })
  )
  keys.explain_c(buffer)
  for letter in ('IODSrRxX'):gmatch('.') do
    if vim.fn.maparg(letter, 'n') == '' then
      vim.keymap.set('n', letter, function()
        util.say(results().advice(tab))
      end, { buffer = buffer, nowait = true, desc = 'What to press instead' })
    end
  end
  vim.keymap.set({ 'n', 'x' }, '<RightMouse>', '<LeftMouse>', { buffer = buffer, desc = 'Go there' })
  vim.keymap.set('n', '<2-LeftMouse>', '<LeftMouse>', { buffer = buffer, desc = 'Go there' })

  vim.api.nvim_create_autocmd('CursorMoved', {
    buffer = buffer,
    callback = function()
      local line = vim.api.nvim_win_get_cursor(its.window)[1]
      if open == its and line ~= its.column then
        results().go_to_cell(its.tab, its.row, line, its.from)
      end
    end,
  })
  vim.api.nvim_create_autocmd('WinEnter', {
    buffer = buffer,
    callback = function()
      come_from_table(its)
    end,
  })
  vim.api.nvim_create_autocmd('BufWriteCmd', {
    buffer = buffer,
    callback = vim.schedule_wrap(function()
      async.go(edit.save, its.tab)
    end),
  })
  vim.api.nvim_create_autocmd('BufWipeout', {
    buffer = buffer,
    callback = function()
      if open == its then
        open = nil
      end
    end,
  })
end

local group = vim.api.nvim_create_augroup('querent.record', {})

-- It stays below a question or a value, and goes with everything else that somebody turns to.
vim.api.nvim_create_autocmd('WinEnter', {
  group = group,
  callback = vim.schedule_wrap(function()
    if open and not util.is_float(0) then
      M.close()
    end
  end),
})

vim.api.nvim_create_autocmd({ 'VimResized', 'WinClosed' }, {
  group = group,
  callback = vim.schedule_wrap(function()
    if open then
      M.update(open.tab)
    end
  end),
})

return M
