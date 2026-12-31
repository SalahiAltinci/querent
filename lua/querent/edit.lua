--- Changes of the rows of a result: what the user has done to them until they are saved, and the
--- saving.
---
--- The text in the window is only a picture. What counts is `tab.edits`, whose rows and columns are
--- those of the engine, so nothing here reads a value back from an aligned and shortened line. The
--- engine makes statements of it, `save.rs` there compares each row with what was on the screen.
local async = require('querent.async')
local cell = require('querent.cell')
local client = require('querent.client')
local connections = require('querent.connections')
local events = require('querent.events')
local float = require('querent.float')
local keys = require('querent.keys')
local sessions = require('querent.session')
local util = require('querent.util')

local save_in_engine = sessions.take_save()
-- What decides whether a write runs. Others can't exchange these for their own any more.
local ask, wait, stopped = float.ask, async.wait, sessions.stopped

local M = {}

--- As many as the engine takes at once.
local MOST = 1000
--- Kept results and those with changes together. The engine holds 20 for each session.
local MOST_TABS = 9

--- U+FFFD, which a driver puts in the place of bytes that are no text.
local UNREADABLE = '\239\191\189'

local problems = vim.api.nvim_create_namespace('querent.edit')

local function results()
  return require('querent.results')
end

--- Nothing has changed.
---
--- - `cells`: by the number of the row and of the column, the new value: a text or `vim.NIL`
--- - `deleted`: the numbers of rows
--- - `new`: rows that aren't in the database yet, each with its values by the number of the column.
---   They stand behind the last row
local function nothing()
  return { cells = {}, deleted = {}, new = {} }
end

--- How many rows are changed, new and deleted.
function M.count(tab)
  local edits = tab.edits
  if not edits then
    return 0, 0, 0
  end
  local changed = 0
  for row in pairs(edits.cells) do
    changed = changed + (edits.deleted[row] and 0 or 1)
  end
  return changed, #edits.new, vim.tbl_count(edits.deleted)
end

--- The same in words, or nothing.
function M.summary(tab)
  local parts = {}
  for index, count in ipairs({ M.count(tab) }) do
    if count > 0 then
      table.insert(parts, util.count(count) .. ' ' .. ({ 'changed', 'new', 'deleted' })[index])
    end
  end
  return #parts > 0 and table.concat(parts, ', ') or nil
end

--- Whether one of these rows has a change.
function M.touches(tab, first, last)
  local edits = tab.edits or nothing()
  for _, rows in ipairs({ edits.cells, edits.deleted }) do
    for row in pairs(rows) do
      if row >= first and row <= last then
        return true
      end
    end
  end
  return false
end

--- How many rows stand behind those of the database.
function M.new_rows(tab)
  return tab.edits and #tab.edits.new or 0
end

local UNSET = { null = '<null>', default = '<default>', needed = '<needed>' }

--- What the user sees of a row, and how it looks, see `grid.line`. `cells` is what the database
--- has, and nothing for a new row.
function M.shown(tab, number, cells)
  local edits = tab.edits
  if not edits then
    return cells
  end
  local has_problem = tab.problems and tab.problems[number]
  if number > tab.count then
    local row, its = {}, edits.new[number - tab.count] or {}
    for column in ipairs(tab.grid.columns) do
      local origin = tab.origin.columns[column]
      row[column] = its[column]
      if row[column] == nil then
        row[column] = { unset = UNSET[origin.unset] or '<null>' }
      end
    end
    return row, { mark = has_problem and '!' or '+', group = 'QuerentNew' }
  end
  local its = edits.cells[number]
  if edits.deleted[number] then
    -- A minus would make another number of what stands behind it.
    return cells, { mark = has_problem and '!' or '×', group = 'QuerentDeleted', all = true }
  elseif not its then
    return cells
  end
  local row, changed = {}, {}
  for column in ipairs(tab.grid.columns) do
    changed[column] = its[column] ~= nil
    if its[column] ~= nil then
      row[column] = its[column]
    else
      row[column] = cells[column]
    end
  end
  return row, { mark = has_problem and '!' or '~', group = 'QuerentChanged', changed = changed }
end

--- The value of a cell that the user has given, if there is one.
function M.value(tab, row, column)
  local edits = tab.edits
  if not edits then
    return nil
  elseif row > tab.count then
    local value = (edits.new[row - tab.count] or {})[column]
    return value == nil and vim.NIL or value
  end
  return edits.cells[row] and edits.cells[row][column]
end

-- Why something can't be changed

--- What `querent/origin` says about a result. Has to be called with `async.go`.
local function learn(tab)
  if tab.origin then
    return tab.origin
  elseif tab.gone then
    return nil, 'the engine has ended since, and with it what it knew about these rows. Run the statement again'
  end
  if tab.learning then
    -- Somebody else has asked already.
    return wait(function(done)
      table.insert(tab.learning, done)
    end)
  end
  tab.learning = {}
  local id = tab.id
  local answer, err = client.request('querent/origin', { result = id }, { quiet = true })
  local waiting = tab.learning
  tab.learning = nil
  if answer and tab.id == id then
    util.without_null(answer)
    for _, column in ipairs(answer.columns) do
      util.without_null(column)
    end
    tab.origin = answer
  end
  local message = err and client.describe(err)
  for _, done in ipairs(waiting) do
    done(tab.origin, message)
  end
  return tab.origin, message
end

--- Asks before the user does, so that the answer is there with the first key.
function M.prepare(tab)
  if tab.kind == 'rows' and tab.class ~= 'write' then
    async.go(function()
      if learn(tab) and not tab.closed then
        results().show_info(tab)
      end
    end)
  end
end

function M.is_editable(tab)
  return tab.origin ~= nil and tab.origin.table ~= nil
end

--- Whether rows can be added and deleted here.
local function rows_problem(tab, origin)
  return origin.problem or origin.fixedRows
end

local function cell_problem(tab, origin, column)
  local its = origin.columns[column]
  return origin.problem or its and its.problem or nil
end

local function refuse(why)
  util.warn('this can\'t be changed: ' .. why)
end

--- Whether rows can change now. Not while they are saved: nobody would know whether the change was
--- a part of it. And there has to be room for another result with changes, because the engine throws
--- the oldest away.
local function may_begin(tab)
  if tab.is_saving then
    local key = keys.first('results', 'cancel')
    util.warn('these rows are just being saved.' .. (key and (' %s cancels that'):format(key) or ''))
    return false
  end
  if tab.unsaved > 0 or tab.kept then
    return true
  end
  local kept = 0
  for _, other in ipairs(tab.session.tabs) do
    kept = kept + ((other.kept or other.unsaved > 0) and 1 or 0)
  end
  if kept >= MOST_TABS then
    util.warn(('%d results are kept or have changes that aren\'t saved, which is the most. Save or close one first'):format(kept))
    return false
  end
  return true
end

-- Changing

--- Shows the reasons why rows weren't saved, each below its row.
local function show_problems(tab)
  if not vim.api.nvim_buf_is_valid(tab.buffer) then
    return
  end
  vim.api.nvim_buf_clear_namespace(tab.buffer, problems, 0, -1)
  for number, lines in pairs(tab.problems or {}) do
    local line = results().line_of(number)
    if line <= vim.api.nvim_buf_line_count(tab.buffer) then
      vim.api.nvim_buf_set_extmark(tab.buffer, problems, line - 1, 0, {
        virt_lines = vim.tbl_map(function(text)
          return { { text, 'QuerentError' } }
        end, lines),
      })
    end
  end
end

--- Draws again what has changed.
local function refresh(tab)
  local changed, new, deleted = M.count(tab)
  local before = tab.unsaved
  tab.unsaved = changed + new + deleted
  if tab.unsaved == 0 then
    tab.edits = nil
  end
  results().draw_changes(tab)
  show_problems(tab)
  if (before == 0) ~= (tab.unsaved == 0) then
    events.emit('sessions')
  end
end

--- Notes how things are, so that `u` can go back to it.
local function remember(tab)
  if not tab.edits then
    tab.edits = nothing()
    client.send('querent/origin', { result = tab.id, hold = true }, {}, function() end)
  end
  table.insert(tab.undo, vim.deepcopy(tab.edits))
  tab.redo = {}
  tab.turn = tab.turn + 1
end

--- Forgets what was wrong with a row, because the user is about to correct it.
local function forgive(tab, row)
  if tab.problems then
    tab.problems[row] = nil
  end
end

--- `original`: what the database has, if it is known in full.
local function set(tab, row, column, value, original)
  remember(tab)
  forgive(tab, row)
  local edits = tab.edits
  if row > tab.count then
    edits.new[row - tab.count][column] = value
  else
    local its = edits.cells[row] or {}
    its[column] = value
    if value == original then
      its[column] = nil
    end
    edits.cells[row] = next(its) and its or nil
  end
  refresh(tab)
end

--- Values that need more than letters. An empty text is none of them.
local NEEDS = { number = 'number', time = 'date or time', boolean = 'boolean', json = 'JSON', binary = 'bytes' }

--- A message about something that was typed. It waits until Neovim has left the insert mode, which
--- empties the line for messages.
local function tell(show, text)
  vim.defer_fn(function()
    show(text)
  end, 50)
end

local function take(tab, row, column, value, original)
  local its = tab.grid.columns[column]
  local null = keys.first('results', 'null')
  if value == '' and NEEDS[its.kind] then
    tell(
      util.warn,
      ('an empty text is no %s, so `%s` stays as it was.%s'):format(
        NEEDS[its.kind],
        its.name,
        null and (' %s makes it null'):format(null) or ''
      )
    )
    return
  end
  set(tab, row, column, value, original)
  if value:lower() == 'null' and null then
    tell(util.say, ('this is the word `%s`. %s sets no value at all'):format(value, null))
  end
end

--- Says so if a row is marked as deleted.
local function is_deleted(tab, row)
  if tab.edits and tab.edits.deleted[row] then
    local key = keys.first('results', 'delete_row')
    util.warn('this row is marked as deleted.' .. (key and (' %s takes the mark away'):format(key) or ''))
    return true
  end
  return false
end

--- Opens a value to be changed as text. Returns whether it did. `options` has `at_end`, and `large`
--- for the window that shows a value in full.
function M.change(options)
  util.clear_message()
  local place = results().place()
  if not place then
    return false
  end
  local tab, row, column = place.tab, place.row, place.column
  local origin = tab.origin
  if origin and origin.problem and not options.is_sure then
    -- The table can have a key by now, or the engine can have read it. Nothing opens before that is
    -- known.
    tab.origin = nil
    async.go(function()
      learn(tab)
      local now = results().place(true)
      if now and now.tab == tab and now.row == row and now.column == column then
        M.change(vim.tbl_extend('force', options, { is_sure = true }))
      end
    end)
    return false
  end
  local why = origin and cell_problem(tab, origin, column)
  if why then
    refuse(why)
    return false
  elseif not may_begin(tab) or is_deleted(tab, row) then
    return false
  end
  local shown = tab.grid.columns[column]
  local original = results().cell_of(tab, row, column)
  local given = M.value(tab, row, column)
  local value = given
  if value == nil then
    value = original
  end
  if value == nil then
    util.say('this row isn\'t here yet')
    return false
  end
  local is_cut = type(value) == 'table'
  if type(value) == 'string' and (value:find('\0', 1, true) or value:find(UNREADABLE, 1, true)) then
    refuse('it has characters that can\'t be shown here, and would lose them')
    return false
  end
  local kind = tab.database
  local id = tab.id
  local window
  window = cell.edit({
    window = place.window,
    line = results().line_of(row),
    byte = place.byte,
    width = place.width,
    value = not is_cut and value or nil,
    title = ('%s  %s'):format(shown.name, shown.type),
    is_document = shown.type == 'jsonb' or shown.type:lower() == 'json' and (kind == 'mysql' or kind == 'oracle'),
    at_end = options.at_end,
    large = options.large,
    done = async.starts(function(new, next_step)
      -- Somebody who types fast can be done before the engine has said whether this can change.
      local its = learn(tab)
      if not its or cell_problem(tab, its, column) then
        if cell.is_typing() then
          cell.stop_typing(vim.api.nvim_get_current_win())
        end
        return
      end
      if tab.closed or tab.id ~= id then
        if new then
          util.warn('the rows have changed meanwhile, so this value was not taken: ' .. util.shorten(util.one_line(new), 60))
        end
        return
      end
      if new then
        take(tab, row, column, new, original)
      end
      if next_step == 'write' then
        async.go(M.save, tab)
      elseif next_step then
        M.go_on(tab, row, column, next_step)
      end
    end),
  })
  async.go(function()
    local origin, problem = learn(tab)
    local reason = not origin and problem or origin and cell_problem(tab, origin, column)
    if reason then
      window.close()
      refuse(reason)
      return
    end
    if not is_cut then
      return
    end
    local whole, err, length = results().whole(tab, row, column)
    if whole == nil or length then
      window.close()
      refuse(
        length and 'only the beginning of this value is here, because it is so long. An `update` can do it'
          or err
      )
      return
    end
    original = whole
    window.fill(whole)
  end)
  return true
end

--- Goes to the next value of the row that can be changed, and opens it. After the last one the
--- cursor stays.
function M.go_on(tab, row, column, by)
  local origin = tab.origin
  local wanted = column + by
  while origin and origin.columns[wanted] and origin.columns[wanted].problem do
    wanted = wanted + by
  end
  local is_open = false
  if origin and origin.columns[wanted] then
    results().go_to_cell(tab, row, wanted)
    is_open = M.change({ at_end = true })
  end
  if not is_open and cell.is_typing() then
    cell.stop_typing(vim.api.nvim_get_current_win())
  end
end

--- Runs `work` once it is known what can be changed, for the place at which the cursor is now.
local function with_origin(check, work)
  util.clear_message()
  local place = results().place(true)
  if not place or not may_begin(place.tab) then
    return
  end
  local id = place.tab.id
  async.go(function()
    if place.tab.origin and place.tab.origin.problem then
      place.tab.origin = nil
    end
    local origin, problem = learn(place.tab)
    local why = not origin and problem or origin and check(place, origin)
    if why then
      refuse(why)
    elseif place.tab.id == id and not place.tab.closed then
      work(place, origin)
    end
  end)
end

function M.null()
  with_origin(function(place, origin)
    if not place.row then
      return 'there is no row here'
    end
    return cell_problem(place.tab, origin, place.column)
  end, function(place)
    if not is_deleted(place.tab, place.row) then
      set(place.tab, place.row, place.column, vim.NIL, results().cell_of(place.tab, place.row, place.column))
    end
  end)
end

local function add(tab, values)
  if tab.lines < tab.count then
    util.say('the rows are still coming in. Try again in a moment')
    return
  end
  remember(tab)
  table.insert(tab.edits.new, values)
  refresh(tab)
  results().go_to_row(tab, tab.count + #tab.edits.new)
end

--- A new row at the end.
function M.add()
  with_origin(function(place, origin)
    return rows_problem(place.tab, origin)
  end, function(place, origin)
    add(place.tab, {})
    if place.tab.edits then
      -- The first one that somebody has to fill in, else the first that can be.
      local first
      for column, its in ipairs(origin.columns) do
        if not its.problem and (its.unset == 'needed' or not first) then
          first = column
          if its.unset == 'needed' then
            break
          end
        end
      end
      results().go_to_cell(place.tab, place.tab.count + #place.tab.edits.new, first or 1)
    end
  end)
end

--- A new row with the values of the one under the cursor, but for what the database computes and a
--- number that it gives.
function M.copy()
  with_origin(function(place, origin)
    if not place.row then
      return 'there is no row here to copy'
    end
    return rows_problem(place.tab, origin)
  end, function(place, origin)
    local tab, values = place.tab, {}
    for column, its in ipairs(origin.columns) do
      -- Two rows can't have the same key. With a key of several columns, one of them may be meant.
      local is_key = #origin.key == 1 and origin.key[1] == column - 1
      if not its.problem and not is_key then
        local value = M.value(tab, place.row, column)
        if value == nil then
          local err, length
          value, err, length = results().whole(tab, place.row, column)
          if value == nil or length then
            refuse(err or ('`%s` is too long to be copied'):format(tab.grid.columns[column].name))
            return
          end
        end
        values[column] = value
      end
    end
    add(tab, values)
  end)
end

--- Marks rows as deleted, or takes the marks away if all of them have one. New rows just go. Without
--- `first` and `last`, so many rows from the cursor on.
function M.delete(first, last, count)
  with_origin(function(place, origin)
    if not (first or place.row) then
      return 'there is no row here'
    end
    return rows_problem(place.tab, origin)
  end, function(place)
    local tab = place.tab
    local from, to = first or place.row, last or place.row + (count or 1) - 1
    from, to = math.max(1, from), math.min(to, tab.count + M.new_rows(tab))
    if to < from then
      return
    elseif to - from >= MOST then
      util.warn(('more than %s rows can\'t be saved at once. A `delete` can do it'):format(util.count(MOST)))
      return
    end
    remember(tab)
    local edits = tab.edits
    local are_marked = true
    for row = from, math.min(to, tab.count) do
      are_marked = are_marked and edits.deleted[row] == true
      forgive(tab, row)
    end
    for row = from, math.min(to, tab.count) do
      edits.deleted[row] = not are_marked or nil
    end
    for row = to, math.max(from, tab.count + 1), -1 do
      table.remove(edits.new, row - tab.count)
      -- The reasons belong to rows by their number.
      tab.problems = nil
    end
    refresh(tab)
  end)
end

--- Goes back or forth by one step.
local function step(from, to, none)
  util.clear_message()
  local place = results().place(true)
  if not place then
    return
  end
  local tab = place.tab
  if not may_begin(tab) then
    return
  end
  local state = table.remove(tab[from])
  if not state then
    util.say(none)
    return
  end
  table.insert(tab[to], vim.deepcopy(tab.edits or nothing()))
  tab.edits, tab.problems = state, nil
  tab.turn = tab.turn + 1
  refresh(tab)
end

function M.undo()
  step('undo', 'redo', 'there is nothing to undo here. What is saved stays saved')
end

function M.redo()
  step('redo', 'undo', 'there is nothing to do again here')
end

-- Saving

--- The changes as the engine wants them, and the row on the screen of each.
local function changes_of(tab)
  local list, rows = {}, {}
  local function values(its)
    local found = {}
    for column in ipairs(tab.grid.columns) do
      if its[column] ~= nil then
        table.insert(found, { column = column - 1, value = its[column] })
      end
    end
    return found
  end
  local numbers = vim.tbl_keys(tab.edits.deleted)
  for row in pairs(tab.edits.cells) do
    if not tab.edits.deleted[row] then
      table.insert(numbers, row)
    end
  end
  table.sort(numbers)
  for _, row in ipairs(numbers) do
    table.insert(rows, row)
    table.insert(
      list,
      tab.edits.deleted[row] and { kind = 'delete', row = row - 1 }
        or { kind = 'update', row = row - 1, values = values(tab.edits.cells[row]) }
    )
  end
  for index, its in ipairs(tab.edits.new) do
    table.insert(rows, tab.count + index)
    table.insert(list, { kind = 'insert', values = values(its) })
  end
  return list, rows
end

--- Notes at each row why it can't be saved. Returns the first reason.
local function note_problems(tab, list, rows)
  tab.problems = {}
  local window = vim.fn.bufwinid(tab.buffer)
  local room = math.max(30, (window ~= -1 and vim.api.nvim_win_get_width(window) or vim.o.columns) - 8)
  local first
  for _, problem in ipairs(list) do
    util.without_null(problem)
    local row = rows[problem.change + 1] or rows[1]
    local lines = tab.problems[row] or {}
    for index, line in ipairs(util.wrap(problem.message, room)) do
      table.insert(lines, (index == 1 and '   ! ' or '     ') .. line)
    end
    if problem.error then
      util.without_null(problem.error)
      for _, text in ipairs({ problem.error.message, problem.error.detail, problem.error.hint }) do
        vim.list_extend(lines, vim.tbl_map(function(line)
          return '    ' .. line
        end, util.quoted(table.concat(util.wrap(text, room), '\n'))))
      end
    end
    tab.problems[row] = lines
    if not first or row < first.row then
      first = { row = row, column = problem.column and problem.column + 1, message = problem.message }
    end
  end
  refresh(tab)
  if first then
    results().go_to_cell(tab, first.row, first.column)
    results().make_room(tab, #tab.problems[first.row])
  end
  return first and first.message or 'the engine doesn\'t say why'
end

--- Shows the statements and asks. Returns whether the user agrees.
local function agree(order, tab, found)
  local production = order.rules.production
  local table_name = tab.origin.table.relation
  local lines, marks = {}, {}
  local function say(text, group)
    for _, line in ipairs(util.wrap(text, math.max(40, math.floor(vim.o.columns * 0.9) - 4))) do
      table.insert(lines, line)
      if group then
        marks[#lines] = { { 0, #line, group } }
      end
    end
  end
  if production then
    say('This changes the production database:', 'QuerentWarning')
  end
  say(('%s of %s on %s: %s'):format(util.many(#found.statements, 'row'), table_name, order.connection, M.summary(tab)))
  table.insert(lines, '')
  for _, statement in ipairs(found.statements) do
    for _, line in ipairs(vim.split(statement.text, '\n', { plain = true })) do
      -- A line break in a value shows as one, and a control character can't hide anything.
      table.insert(lines, '  ' .. line:gsub('\r', '^M'))
    end
  end
  table.insert(lines, '')
  for _, note in ipairs(found.notes) do
    say(note .. '.', 'QuerentWarning')
  end
  if tab.unsure then
    say(
      'Nobody knows whether the last attempt has worked. Look first, or new rows may be there twice.',
      'QuerentWarning'
    )
  end
  local session = order.session
  if session.transaction == 'open' then
    say('This happens in the transaction that is open. It stays open, and only its commit keeps the changes.')
  elseif session.lost then
    say(util.sentence(sessions.LOST[session.lost]), 'QuerentWarning')
    say('What is saved now is kept at once.')
  else
    say('All of it is saved, or nothing.')
  end
  return wait(function(done)
    ask({
      title = (production and 'PRODUCTION: ' or 'Save on ') .. order.connection,
      lines = lines,
      marks = marks,
      choices = {
        {
          key = 'y',
          text = session.transaction == 'open' and 'Yes, do it in the open transaction'
            or 'Yes, save it on ' .. order.connection,
          value = true,
        },
      },
      no = 'No, go on editing',
      danger = production,
    }, done)
  end) == true
end

local STILL_HERE = 'Your changes are still here'

--- Returns whether all is saved, and what to do once the order is over.
local function carry_out(order, tab)
  local session = order.session
  local list, rows = changes_of(tab)
  if #list > MOST then
    util.warn(('%s rows are too many to save at once. The most is %s'):format(util.count(#list), util.count(MOST)))
    return false
  end
  local id, turn = tab.id, tab.turn
  local found, err = client.request('querent/changes', { result = id, changes = list })
  if not found then
    local text = err.code == client.NOT_FOUND
        and 'the engine doesn\'t have these rows any more, so nothing was saved. ' .. STILL_HERE .. ' to read and copy'
      or err.code == client.OUTDATED and ('`%s` has been changed since these rows were read, so nothing was saved. Run the statement again'):format(order.connection)
      or client.describe(err)
    util.warn(text)
    return false
  end
  if #found.problems > 0 then
    util.warn('not saved: ' .. note_problems(tab, found.problems, rows))
    return false
  elseif tab.version ~= found.version then
    util.warn(('`%s` has been changed since these rows were read, so nothing was saved. Run the statement again'):format(order.connection))
    return false
  elseif #found.statements == 0 then
    tab.edits, tab.problems, tab.undo, tab.redo = nil, nil, {}, {}
    refresh(tab)
    util.say('the database has these values already')
    return true
  end
  order.version, order.rules = found.version, found.rules
  local known = connections.get(order.connection)
  if known and not vim.deep_equal(known.rules, order.rules) then
    known.rules = order.rules
    events.emit('connections')
  end
  if session.transaction == 'failed' then
    util.warn('the transaction has failed, and the database accepts nothing before `:Querent rollback`. ' .. STILL_HERE)
    return false
  elseif session.id and session.version ~= order.version and session.transaction ~= 'idle' then
    util.warn(('`%s` was changed, but the transaction is open with the old settings. Commit it or roll it back first'):format(order.connection))
    return false
  end
  order.may_write = true
  if not agree(order, tab, found) then
    util.say('nothing was saved')
    return false
  end
  local why = stopped(order)
  if why or tab.closed or tab.id ~= id or tab.turn ~= turn then
    util.warn((why or 'the rows have changed meanwhile') .. ', so nothing was saved')
    return false
  end
  session.lost = nil
  tab.is_saving = true
  local answer
  answer, err = save_in_engine(order, {
    result = id,
    changes = list,
    statements = vim.tbl_map(function(statement)
      return statement.text
    end, found.statements),
  })
  if tab.closed then
    return false
  end
  local is_unknown = err and err.is_unknown or answer and answer.outcome == 'unknown'
  if is_unknown then
    tab.unsure = true
    util.warn(
      'the connection ended while this was being saved. Nobody knows whether it was. Run the statement again and look, before you save again'
    )
    return false
  elseif not answer then
    util.warn(('not saved: %s. %s'):format(client.describe(err), STILL_HERE))
    return false
  end
  local is_done = answer.outcome ~= 'notSaved'
  local lost = session.lost and ' ' .. util.sentence(sessions.LOST[session.lost]) or ''
  if not is_done then
    if answer.result then
      results().refill(tab, answer)
    end
    if #(answer.problems or {}) > 0 then
      util.warn(('not saved: %s.%s'):format(note_problems(tab, answer.problems, rows), lost))
    else
      local text = answer.error and client.describe({ message = answer.error.message, data = answer.error })
      util.warn(('not saved: %s. %s.%s'):format(text or 'the engine doesn\'t say why', STILL_HERE, lost))
    end
    return false
  end
  tab.edits, tab.problems, tab.undo, tab.redo, tab.unsure = nil, nil, {}, {}, nil
  tab.unsaved = 0
  tab.in_transaction = answer.outcome == 'open'
  vim.list_extend(tab.notices, answer.notices)
  results().refill(tab, answer)
  events.emit('sessions')
  local commit = '`:Querent commit` keeps the changes, `:Querent rollback` undoes them'
  local text = util.many(#found.statements, 'row')
    .. (answer.outcome == 'saved' and ' saved' or (' changed in the open transaction. ' .. commit))
  if answer.notes then
    text = text .. '. The database has made something else of what you typed: ' .. table.concat(answer.notes, ', ')
  end
  if answer.incomplete and tab.class ~= 'read' then
    text = text .. '. Values from elsewhere are as they were: run the statement again to see them'
  end
  util.say(text)
  return true, answer.incomplete and tab.class == 'read'
end

--- Saves the changes of a result after a question. Returns whether that has worked. Has to be
--- called with `async.go`. `within` is an order that runs already, whose statement comes next.
function M.save(tab, within)
  util.clear_message()
  if tab.closed then
    return false
  elseif tab.unsaved == 0 then
    util.say('there is nothing to save. The rows are as they were read')
    return true
  elseif tab.gone then
    util.warn('the engine has ended since these rows were read, so they can\'t be saved from here. ' .. STILL_HERE .. ' to read and copy')
    return false
  elseif tab.connection ~= tab.session.connection then
    util.warn(('these rows are from %s, but the file has the connection %s now'):format(tab.connection, tab.session.connection))
    return false
  end
  local session = tab.session
  local order = within or sessions.begin(session)
  if not order then
    util.warn('a statement is still running. Save again when it is over')
    return false
  end
  local ok, worked, again = xpcall(carry_out, debug.traceback, order, tab)
  tab.is_saving = false
  if not within then
    -- Whatever happens, the next statement can run.
    sessions.finish(order)
  end
  if not ok then
    error(worked, 0)
  end
  if again and not within and not tab.closed then
    -- Values that the statement computes, or that are from another table.
    results().run_again(tab)
  end
  return worked
end

--- Asks what becomes of the changes in a result before `what` happens. Returns whether it may go
--- on. Has to be called with `async.go`. `within` as in `M.save`.
function M.settle(tab, what, within)
  if tab.unsaved == 0 or tab.closed then
    return true
  end
  results().bring(tab)
  local choice = wait(function(done)
    ask({
      title = what,
      lines = {
        ('The rows of `%s` have changes that aren\'t saved:'):format(tab.title),
        M.summary(tab) .. ', on ' .. tab.connection,
      },
      choices = {
        { key = 's', text = 'Save them. The statements come first', value = 'save' },
        { key = 'd', text = 'Throw them away', value = 'discard' },
      },
      no = 'Stay here, change nothing',
      danger = tab.production,
    }, done)
  end)
  if choice == 'save' then
    return M.save(tab, within)
  elseif choice == 'discard' then
    if not tab.closed then
      tab.edits, tab.problems, tab.undo, tab.redo = nil, nil, {}, {}
      refresh(tab)
    end
    return true
  end
  return false
end

--- The same for all results of a session.
function M.settle_all(session, what)
  for _, tab in ipairs(sessions.unsaved(session)) do
    if not M.settle(tab, what) then
      return false
    end
  end
  return true
end

--- What `:w` does in a result.
function M.write(tab, file)
  -- With changes in it, Neovim also keeps a buffer that isn't on the screen from being forgotten.
  if file ~= vim.api.nvim_buf_get_name(tab.buffer) then
    local key = keys.first('results', 'copy')
    util.warn('rows can\'t be written to a file from here' .. (key and ('. %s copies them'):format(key) or ''))
  elseif vim.api.nvim_get_current_buf() ~= tab.buffer then
    util.warn(('the changes in the result `%s` aren\'t saved. `:w` there saves them'):format(tab.title))
  else
    vim.schedule(function()
      -- After `:wqall` the question about leaving says the same and more.
      if not require('querent.leave').is_asking() then
        async.go(M.save, tab)
      end
    end)
  end
end

return M
