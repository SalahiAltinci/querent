--- Changes of the rows of a result: what the user has done to them until they are saved, and the
--- saving.
---
--- The text in the window is only a picture. What counts is `tab.edits`, whose rows and columns are
--- those of the engine, so nothing here reads a value back from an aligned and shortened line. The
--- engine makes statements of it, `save.rs` there compares each row with what was on the screen.
---
--- A key that begins a text has to begin it at once, or what is typed next would be keys of the
--- table. So where the engine has to answer first, Neovim waits for it a moment, see `util.hold`, and
--- where nothing can begin, `util.swallow` takes what somebody types on.
local async = require('querent.async')
local cell = require('querent.cell')
local client = require('querent.client')
local connections = require('querent.connections')
local events = require('querent.events')
local float = require('querent.float')
local keys = require('querent.keys')
local grid = require('querent.grid')
local history = require('querent.history')
local bound_rows = require('querent.rows')
local sessions = require('querent.session')
local sql = require('querent.sql')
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

--- Whether a value has got blanks or a line break at its end. Nobody would see them.
local function has_new_end(value, original)
  if type(value) ~= 'string' or not value:find('%s$') then
    return false
  end
  local _, rest = grid.split_end(value)
  return type(original) ~= 'string' or select(2, grid.split_end(original)) ~= rest
end

--- What the user sees of a row, and how it looks, see `grid.line`. Its `mark` stands in front of the
--- row, in the color of `sign`. `cells` is what the database has, and nothing for a new row.
function M.shown(tab, number, cells)
  local edits = tab.edits
  local problem = tab.problems[number]
  if not edits then
    return cells
  end
  local sign = problem and 'QuerentError' or nil
  local ends = {}
  if number > tab.count then
    local row, its = {}, edits.new[number - tab.count] or {}
    for column in ipairs(tab.grid.columns) do
      local origin = tab.origin.columns[column]
      row[column] = its[column]
      ends[column] = has_new_end(its[column])
      if row[column] == nil then
        row[column] = { unset = UNSET[origin.unset] or '<null>' }
      end
    end
    return row, { mark = problem and '!' or '+', group = 'QuerentNew', sign = sign, ends = ends }
  end
  local its = edits.cells[number]
  if edits.deleted[number] then
    -- A minus would make another number of what stands behind it.
    return cells, { mark = problem and '!' or '×', group = 'QuerentDeleted', sign = sign, all = true }
  elseif not its then
    return cells
  end
  local row, changed = {}, {}
  for column in ipairs(tab.grid.columns) do
    changed[column] = its[column] ~= nil
    if its[column] ~= nil then
      row[column] = its[column]
      ends[column] = has_new_end(its[column], cells[column])
    else
      row[column] = cells[column]
    end
  end
  return row, { mark = problem and '!' or '~', group = 'QuerentChanged', sign = sign, changed = changed, ends = ends }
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

--- Whether the user has said what a new row gets there, null for example.
local function is_given(tab, row, column)
  return (tab.edits.new[row - tab.count] or {})[column] ~= nil
end

-- Why something can't be changed

--- Why the engine can't change or save these rows any more, or nothing. Their session ends when the file
--- gets another connection, and with the engine.
local function why_gone(tab)
  if tab.connection ~= tab.session.connection then
    return ('these rows are from %s, and the file has the connection %s now'):format(tab.connection, tab.session.connection)
  end
  return tab.gone and 'the engine doesn\'t have these rows any more' or nil
end

--- Whether changes of these rows can still be saved.
function M.can_save(tab)
  return not why_gone(tab)
end

--- What `querent/origin` says about a result. Has to be called with `async.go`.
local function learn(tab)
  if tab.plan then
    return nil, 'it is a plan, which the database has written'
  elseif tab.origin then
    return tab.origin
  elseif tab.gone then
    return nil, why_gone(tab) .. '. Run the statement again to change them'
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

--- What it knows by the next key. Waits a moment for the answer, because whatever is typed next
--- depends on it.
local function known(tab, milliseconds)
  local gone = why_gone(tab)
  if gone then
    -- Nothing could save it.
    return nil, gone .. '. Run the statement again to change them'
  elseif tab.origin and not tab.origin.problem then
    return tab.origin
  end
  -- The table can have a key by now, or the engine can have read it.
  tab.origin = nil
  local origin, problem
  local is_done = false
  async.go(function()
    origin, problem = learn(tab)
    is_done = true
  end)
  util.hold(function()
    return is_done
  end, milliseconds)
  return origin, problem or 'the engine hasn\'t said yet what can be changed here. Try again in a moment'
end

function M.is_editable(tab)
  return tab.origin ~= nil and tab.origin.table ~= nil and not why_gone(tab)
end

--- Whether rows can be added, but not changed, because the table has no key.
function M.only_adds(tab)
  return tab.origin ~= nil and tab.origin.table == nil and tab.origin.addsTo ~= nil and not why_gone(tab)
end

--- Why no row can be deleted here, or nothing.
local function rows_problem(origin)
  return origin.problem or origin.fixedRows
end

--- Why no row can be added. For that, a table needs no key.
local function add_problem(origin)
  if origin.addsTo then
    return nil
  end
  return rows_problem(origin)
end

--- Why a value can't be changed. A new row has no other rule than its column.
local function cell_problem(tab, origin, row, column)
  local its = origin.columns[column]
  local problem = its and its.problem or nil
  if row and row > tab.count and origin.addsTo then
    return problem
  end
  return origin.problem or problem
end

--- Whether it is certain that this value can be changed.
function M.can_change(tab, row, column)
  return M.is_editable(tab) and cell_problem(tab, tab.origin, row, column) == nil
end

--- `begins_text`: with this key, somebody wanted to begin to type.
local function refuse(why, begins_text)
  util.warn('this can\'t be changed: ' .. why)
  if begins_text then
    util.swallow()
  end
end

--- Whether rows can change now. Not while they are saved: nobody would know whether the change was
--- a part of it. And there has to be room for another result with changes, because the engine throws
--- the oldest away.
local function may_begin(tab, begins_text)
  if tab.is_saving and not tab.is_slow then
    -- Most are saved before the next letter comes.
    tab.is_slow = not util.hold(function()
      return not tab.is_saving
    end, 1500)
  end
  if tab.is_saving then
    if begins_text then
      util.swallow()
    end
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
  for number, problem in pairs(tab.problems) do
    local line = results().line_of(number)
    if line <= vim.api.nvim_buf_line_count(tab.buffer) then
      vim.api.nvim_buf_set_extmark(tab.buffer, problems, line - 1, 0, {
        virt_lines = vim.tbl_map(function(text)
          return { { text, 'QuerentError' } }
        end, problem.lines),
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

--- Notes how things are, so that `u` can go back to it. Returns that.
local function remember(tab)
  if not tab.edits then
    tab.edits = nothing()
    client.send('querent/origin', { result = tab.id, hold = true }, {}, function() end)
  end
  local before = vim.deepcopy(tab.edits)
  table.insert(tab.undo, before)
  tab.redo = {}
  tab.turn = tab.turn + 1
  return before
end

--- Forgets what was wrong with a row, because the user is about to correct it.
local function forgive(tab, row)
  tab.problems[row] = nil
end

--- Forgets what was wrong with rows that are another way now than they were. The reasons for the
--- others are still true. New rows are known by their number, which can be that of another one.
local function forgive_changed(tab, before)
  local now = tab.edits or nothing()
  before = before or nothing()
  local is_same_new = vim.deep_equal(before.new, now.new)
  for row in pairs(tab.problems) do
    local is_same = row > tab.count and is_same_new
      or row <= tab.count
        and before.deleted[row] == now.deleted[row]
        and vim.deep_equal(before.cells[row], now.cells[row])
    if not is_same then
      forgive(tab, row)
    end
  end
end

--- A message about something that was typed. It waits until Neovim has left the insert mode, which
--- empties the line for messages.
local function tell(show, text)
  vim.defer_fn(function()
    show(text)
  end, 50)
end

--- Sets a column in some rows, as one step. Rows that are marked as deleted stay as they are.
--- `new` is the value, or a function that gives it for a row. `original`: what the database has,
--- where the table knows only the beginning.
local function set(tab, rows, column, new, original)
  local redo = tab.redo
  local before = remember(tab)
  local edits = tab.edits
  for _, row in ipairs(rows) do
    forgive(tab, row)
    local value = new
    if type(new) == 'function' then
      value = new(row)
    end
    if row > tab.count then
      edits.new[row - tab.count][column] = value
    elseif not edits.deleted[row] then
      local its = edits.cells[row] or {}
      its[column] = value
      if value == (original or results().cell_of(tab, row, column)) then
        its[column] = nil
      end
      edits.cells[row] = next(its) and its or nil
    end
  end
  if vim.deep_equal(before, edits) then
    -- Otherwise the next `u` would do nothing that somebody can see.
    table.remove(tab.undo)
    tab.redo = redo
    tell(util.say, #rows == 1 and 'this is the value already' or 'all of them have this value already')
  end
  refresh(tab)
end

--- Values that need more than letters. An empty text is none of them.
local NEEDS = { number = 'number', time = 'date or time', boolean = 'boolean', json = 'JSON', binary = 'bytes' }

--- Nothing happens to a row of which nobody can tell where it is now.
function M.say_changed()
  util.warn('the rows have been read again meanwhile, and which one this key meant isn\'t certain. So it did nothing')
end

--- What a key is for, from the moment at which it is pressed: the result, the row and the column under
--- the cursor, and the rows of a selection, all bound to what they are in the database. Whatever waits
--- after that has to call `find_again` before it changes something. `selected` is the first and the last
--- row of a selection.
function M.place_for(selected)
  util.clear_message()
  local place = results().place(true)
  if not place then
    return nil
  end
  local tab = place.tab
  if place.row then
    place.at = bound_rows.bind(tab, place.row)
  end
  if selected then
    local first, last = math.max(1, selected[1]), math.min(selected[2], tab.count + M.new_rows(tab))
    place.selected, place.all = { first, last }, {}
    -- More than that is refused later.
    for row = first, math.min(last, first + MOST) do
      table.insert(place.all, bound_rows.bind(tab, row))
    end
  end
  return place
end

--- Looks where the rows of a place are now. Returns whether that is certain, after a message if not.
local function find_again(place)
  local tab = place.tab
  if tab.closed or not place.at then
    return not tab.closed
  end
  local before = tab.id
  local row = bound_rows.now(place.at)
  local all = row and place.all and bound_rows.all_now(place.all)
  local is_certain = row ~= nil and (not place.all or all ~= nil) and tab.id == before
  if all and #all > 0 then
    -- They are still next to each other, or it isn't what was selected.
    is_certain = is_certain and all[#all] - all[1] == #all - 1
    if tab.id ~= place.at.id then
      place.selected = { all[1], all[#all] }
    end
  end
  if not is_certain then
    M.say_changed()
    return false
  end
  place.row = row
  return true
end

--- What `.` repeats: a `value`, which can be null, or how many rows were `deleted`. `is_many`: each row
--- got a text of its own, which nothing can repeat. Any result can be where it happened.
local last_change

--- Takes a value that was typed or pasted. `original` is what the database has in the only row, if it
--- is longer than what the table knows.
local function take(tab, rows, column, value, original)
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
  set(tab, rows, column, value, #rows == 1 and original or nil)
  last_change = { value = value }
  if type(value) == 'string' and value:lower() == 'null' and null then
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

--- The rows that a key is for: those of a selection, or the one under the cursor. Without those that
--- are marked as deleted. Returns nothing when there is none, after a message.
local function rows_for(tab, row, selected)
  if not selected then
    return not is_deleted(tab, row) and { row } or nil
  end
  local list, skipped = {}, 0
  for number = math.max(1, selected[1]), math.min(selected[2], tab.count + M.new_rows(tab)) do
    if tab.edits and tab.edits.deleted[number] then
      skipped = skipped + 1
    else
      table.insert(list, number)
    end
  end
  if #list > MOST then
    util.warn(('more than %s rows can\'t be saved at once. An `update` can do it'):format(util.count(MOST)))
    return nil
  elseif #list == 0 then
    util.warn(skipped > 0 and 'these rows are marked as deleted' or 'there is no row here')
    return nil
  end
  for _, number in ipairs(list) do
    if number <= tab.count and results().cell_of(tab, number, 1) == nil then
      util.say('these rows aren\'t all here yet. Try again in a moment')
      return nil
    end
  end
  return list
end

--- Opens a value to be changed as text. Returns whether it did. `options`:
---
--- - `at`: `end`, or nothing for the letter under the cursor. `is_behind` begins behind that
--- - `is_empty`: begin with nothing
--- - `is_selected`: what is typed replaces the value, and an arrow key keeps it
--- - `rows`: the first and the last one of a selection, which all get the value
--- - `large`: in the window that shows a value in full
function M.change(options)
  local place = M.place_for(options.rows)
  if not place or not place.row then
    return false
  end
  local tab, column = place.tab, place.column
  if not may_begin(tab, true) then
    return false
  end
  local origin, problem = known(tab, 300)
  if not find_again(place) then
    util.swallow()
    return false
  end
  local row = place.row
  if tab.id ~= place.at.id or tab.layout ~= place.layout then
    -- The line and the width of the value can be others.
    results().go_to_cell(tab, row, column)
    local now = results().place()
    if not now or now.tab ~= tab or now.row ~= row or now.column ~= column then
      M.say_changed()
      util.swallow()
      return false
    end
    place.window, place.line, place.byte, place.width = now.window, now.line, now.byte, now.width
  end
  local why = origin and cell_problem(tab, origin, row, column) or (tab.gone or tab.plan) and problem
  if why then
    refuse(why, true)
    return false
  end
  local rows = rows_for(tab, row, place.selected)
  if not rows then
    util.swallow()
    return false
  end
  local shown = tab.grid.columns[column]
  local original = results().cell_of(tab, row, column)
  local value = M.value(tab, row, column)
  if value == nil then
    value = original
  end
  if value == nil then
    util.say('this row isn\'t here yet')
    util.swallow()
    return false
  end
  local is_cut = type(value) == 'table'
  if type(value) == 'string' and not options.is_empty and (value:find('\0', 1, true) or value:find(UNREADABLE, 1, true)) then
    refuse('it has characters that can\'t be shown here, and would lose them', true)
    return false
  end
  local kind = tab.database
  local type_name = shown.type:lower()
  local id = tab.id
  local bound = vim.tbl_map(function(number)
    return bound_rows.bind(tab, number)
  end, rows)
  local window
  local function take_new(new)
    -- Nothing reads the rows again while somebody types. But if it happens, the value goes to its own
    -- row or nowhere, and the text is still there.
    local now = not tab.closed and bound_rows.all_now(bound)
    if not now then
      vim.fn.setreg('"', new)
      util.warn('the rows have been read again meanwhile, so this value was not taken. `:registers "` shows it')
      return
    end
    row = tab.id == id and row or now[1]
    take(tab, now, column, new, is_cut and original or nil)
  end
  local letters = place.letters
  if options.is_behind and value ~= vim.NIL and value ~= '' then
    letters = letters + 1
  end
  window = cell.edit({
    window = place.window,
    line = place.line or results().line_of(row),
    byte = place.byte,
    width = place.width,
    value = (not is_cut or options.is_empty) and (is_cut and '' or value) or nil,
    unset = row > tab.count and not is_given(tab, row, column) and UNSET[tab.origin.columns[column].unset] or nil,
    title = ('%s  %s%s'):format(shown.name, shown.type, #rows > 1 and (' · in %s'):format(util.many(#rows, 'row')) or ''),
    is_json = type_name == 'json' or type_name == 'jsonb' or shown.kind == 'json',
    is_document = type_name == 'jsonb' or type_name == 'json' and (kind == 'mysql' or kind == 'oracle'),
    at = options.at or letters,
    is_empty = options.is_empty,
    is_selected = options.is_selected,
    save_keys = keys.of('results', 'save'),
    window_keys = vim.list_extend(vim.list_extend({}, keys.of('results', 'history')), keys.of('results', 'tabs')),
    large = options.large,
    changed = function(ways)
      results().set_editing(tab, { column = column, rows = #rows, ways = ways })
    end,
    closed = function()
      results().set_editing(tab, nil)
    end,
    take = function(new)
      if tab.origin and not cell_problem(tab, tab.origin, row, column) then
        take_new(new)
      end
    end,
    done = async.starts(function(new, next_step)
      -- Somebody who types fast can be done before the engine has said whether this can change.
      local its = learn(tab)
      if not its or cell_problem(tab, its, row, column) then
        if cell.is_typing() then
          cell.stop_typing(vim.api.nvim_get_current_win())
        end
        return
      end
      if new then
        take_new(new)
      end
      if next_step == 'write' then
        -- After `:wqall` the question about leaving says the same and more.
        if not require('querent.leave').is_asking() then
          async.go(M.save, tab)
        end
        return
      elseif next_step and next_step.columns then
        M.go_on(tab, row, column, next_step.columns)
      elseif next_step and place.line then
        -- In the window with one row, the next column is below.
        results().go_to_cell(tab, row, column + next_step.rows)
      elseif next_step then
        results().go_to_cell(tab, row + next_step.rows, column)
      end
      if not tab.editing then
        results().finish_editing(tab)
      end
    end),
  })
  async.go(function()
    local its, trouble = learn(tab)
    local reason = not its and trouble or its and cell_problem(tab, its, row, column)
    if reason then
      window.close()
      refuse(reason, true)
      return
    end
    if not is_cut or options.is_empty then
      return
    end
    local whole, err, length = results().whole(tab, row, column)
    if whole == nil or length then
      window.close()
      refuse(
        length and 'only the beginning of this value is here, because it is so long. An `update` can do it'
          or err,
        true
      )
      return
    end
    original = whole
    window.fill(whole)
  end)
  results().flush_pastes()
  return true
end

--- Goes to the next value of the row that can be changed, and opens it. After the last one the
--- cursor stays.
function M.go_on(tab, row, column, by)
  local origin = tab.origin
  local wanted = column + by
  while origin and origin.columns[wanted] and cell_problem(tab, origin, row, wanted) do
    wanted = wanted + by
  end
  local is_open = false
  if origin and origin.columns[wanted] then
    results().go_to_cell(tab, row, wanted)
    is_open = M.change({ at = 'end', is_selected = true })
  end
  if not is_open and cell.is_typing() then
    cell.stop_typing(vim.api.nvim_get_current_win())
  end
end

--- Runs `work` once it is known what can be changed, for the place at which the cursor is now.
--- `begins_text`: whoever presses this types on at once.
local function with_origin(place, check, work, begins_text)
  if not place or not may_begin(place.tab, begins_text) then
    return
  end
  local origin, problem = known(place.tab)
  -- A new row stands at the end, wherever the cursor is.
  if not begins_text and not find_again(place) then
    return
  end
  local why = not origin and problem or origin and check(place, origin)
  if why then
    refuse(why, begins_text)
  else
    work(place, origin)
  end
  results().flush_pastes()
end

local function check_cell(place, origin)
  if not place.row then
    return 'there is no row here'
  end
  return cell_problem(place.tab, origin, place.row, place.column)
end

--- `selected` is the first and the last row of a selection, here and below.
function M.null(selected)
  with_origin(M.place_for(selected), check_cell, function(place)
    local rows = rows_for(place.tab, place.row, place.selected)
    if rows then
      set(place.tab, rows, place.column, vim.NIL)
      last_change = { value = vim.NIL }
    end
  end)
end

--- Gives each row its own text, as one step.
local function put_lines(tab, first, column, lines)
  local its = tab.grid.columns[column]
  local values, skipped = {}, 0
  for index, line in ipairs(lines) do
    local row = first + index - 1
    if tab.edits and tab.edits.deleted[row] or line == '' and NEEDS[its.kind] then
      skipped = skipped + 1
    else
      values[row] = line
    end
  end
  if next(values) then
    set(tab, vim.tbl_keys(values), column, function(row)
      return values[row]
    end)
    last_change = { is_many = true }
  end
  if skipped > 0 then
    util.warn(('%s stayed as before: marked as deleted, or without a text where a %s is needed'):format(util.many(skipped, 'row'), NEEDS[its.kind] or 'value'))
  else
    util.say(('%s got one line each'):format(util.many(#lines, 'row')))
  end
end

--- What to do with several lines for several rows, when it isn't plain that each row gets one.
local function ask_about_lines(tab, count, lines)
  local has_columns = vim.iter(lines):any(function(line)
    return line:find('\t', 1, true) ~= nil
  end)
  return wait(function(done)
    ask({
      title = 'Paste into ' .. util.many(count, 'row'),
      lines = {
        #lines ~= count and ('What was copied has %s, and %s are selected.'):format(util.many(#lines, 'line'), util.many(count, 'row'))
          or 'What was copied has several columns, and this is one.',
        has_columns and 'Copy one column at a time, and as many lines as rows, to give each row its own value.'
          or 'Select as many rows as lines to give each row its own.',
      },
      choices = { { key = 'w', text = ('Put the whole text into each of the %s'):format(util.many(count, 'row')), value = true } },
      no = 'Put in nothing',
      danger = tab.production,
    }, done)
  end)
end

--- Puts a text or null into the value under the cursor, or into the same column of all selected rows.
--- As many lines as rows go one into each, as a column of a spreadsheet does. `place` is from
--- `place_for`. `is_exact`: it is a value that was copied here.
function M.put(value, place, is_exact)
  with_origin(place, check_cell, function()
    local tab, column, selected = place.tab, place.column, place.selected
    local rows = rows_for(tab, place.row, selected)
    if not rows then
      return
    elseif value == vim.NIL then
      set(tab, rows, column, value)
      last_change = { value = value }
      return
    end
    local lines = vim.split((value:gsub('\r?\n$', '')), '\r?\n')
    local first = selected and math.max(1, selected[1]) or place.row
    local count = selected and math.min(selected[2], tab.count + M.new_rows(tab)) - first + 1 or 1
    if count == 1 or #lines == 1 then
      take(tab, rows, column, value)
      if count == 1 and #lines > 1 and not is_exact then
        tell(util.say, ('%d lines went into this value. Select %d rows to give each its own line'):format(#lines, #lines))
      end
    elseif #lines == count and not value:find('\t', 1, true) then
      put_lines(tab, first, column, lines)
    else
      async.go(function()
        if ask_about_lines(tab, count, lines) and may_begin(tab) and find_again(place) then
          local now = rows_for(tab, place.row, place.selected)
          if now then
            take(tab, now, column, value)
          end
        end
      end)
    end
  end)
end

--- Repeats the last change where the cursor is, as Vim does: the same text or null in the value there,
--- or as many rows marked as deleted. With a number in front, in so many rows from the cursor on.
function M.again(selected)
  local its, count = last_change, vim.v.count
  if not its or its.is_many then
    util.say(
      its and 'the last change gave each row a text of its own, and that can\'t be repeated'
        or 'there is no change yet to repeat'
    )
    return
  elseif its.deleted then
    M.delete(selected and selected[1], selected and selected[2], count > 0 and count or its.deleted, true)
    return
  end
  local here = not selected and count > 1 and results().place()
  with_origin(M.place_for(here and { here.row, here.row + count - 1 } or selected), check_cell, function(place)
    local rows = rows_for(place.tab, place.row, place.selected)
    if rows and its.value == vim.NIL then
      set(place.tab, rows, place.column, vim.NIL)
    elseif rows then
      take(place.tab, rows, place.column, its.value)
    end
  end)
end

--- Puts in what was copied.
function M.paste(selected)
  local place = M.place_for(selected)
  local value, why, is_exact = results().pasted()
  if value == nil then
    util.clear_message()
    util.say(why)
    return
  end
  M.put(value, place, is_exact)
end

--- Takes back all changes of rows, whatever has changed since elsewhere.
function M.revert(selected)
  local place = M.place_for(selected)
  if not place or not may_begin(place.tab) or not find_again(place) then
    return
  end
  local tab = place.tab
  selected = place.selected
  local from = selected and selected[1] or place.row or 0
  local to = selected and selected[2] or place.row or 0
  local touched = false
  for row = math.max(1, from), math.min(to, tab.count + M.new_rows(tab)) do
    touched = touched or row > tab.count or M.touches(tab, row, row)
  end
  if not touched then
    util.say(selected and 'these rows have no changes' or 'this row has no changes')
    return
  end
  local before = remember(tab)
  local edits = tab.edits
  for row = math.max(1, from), math.min(to, tab.count) do
    edits.cells[row], edits.deleted[row] = nil, nil
    forgive(tab, row)
  end
  for row = math.min(to, tab.count + #edits.new), math.max(from, tab.count + 1), -1 do
    table.remove(edits.new, row - tab.count)
  end
  forgive_changed(tab, before)
  refresh(tab)
end

local function add(tab, values)
  if tab.lines < tab.count then
    util.say('the rows are still coming in. Try again in a moment')
    return false
  end
  remember(tab)
  table.insert(tab.edits.new, values)
  refresh(tab)
  results().go_to_row(tab, tab.count + #tab.edits.new)
  return true
end

--- The first column of a new row that somebody has to fill in, else the first that the database
--- doesn't fill, else the first that can be.
local function first_needed(tab, origin, values)
  local first, empty
  for column, its in ipairs(origin.columns) do
    if not its.problem and values[column] == nil then
      if its.unset == 'needed' then
        return column
      end
      first = first or column
      empty = empty or its.unset ~= 'default' and column or nil
    end
  end
  return empty or first
end

--- A new row at the end, with its first value open.
function M.add()
  with_origin(M.place_for(), function(_, origin)
    return add_problem(origin)
  end, function(place, origin)
    local tab = place.tab
    if not add(tab, {}) then
      util.swallow()
      return
    end
    results().go_to_cell(tab, tab.count + #tab.edits.new, first_needed(tab, origin, {}) or 1)
    M.change({ at = 'end' })
  end, true)
end

--- The values of a row for a copy of it, or nothing and why not. Has to be called with `async.go`.
local function values_of(tab, origin, row)
  local values, hidden = {}, {}
  for column, its in ipairs(origin.columns) do
    -- Two rows can't have the same key. With a key of several columns, one of them may be meant.
    local is_key = #origin.key == 1 and origin.key[1] == column - 1
    if not its.problem and not is_key then
      local value = M.value(tab, row, column)
      if value == nil then
        local err, length
        value, err, length = results().whole(tab, row, column)
        if value == nil or length then
          return nil, err or ('`%s` is too long to be copied'):format(tab.grid.columns[column].name)
        end
        hidden[column] = true
      end
      values[column] = value
    end
  end
  if row <= tab.count then
    -- MySQL shows only a part of the digits of some numbers.
    local answer, err = client.request('querent/exact', { result = tab.id, row = row - 1 }, { quiet = true })
    if not answer then
      return nil, client.describe(err)
    end
    local rounded = {}
    for _, its in ipairs(answer.values) do
      local column = its.column + 1
      if hidden[column] and type(its.value) == 'string' then
        values[column] = its.value
      elseif hidden[column] then
        table.insert(rounded, ('`%s`'):format(tab.grid.columns[column].name))
      end
    end
    return values, nil, #rounded > 0 and table.concat(rounded, ', ') or nil
  end
  return values
end

--- A new row with the values of the one under the cursor, but for what the database computes and a
--- number that it gives.
function M.copy()
  with_origin(M.place_for(), function(place, origin)
    if not place.row then
      return 'there is no row here to copy'
    end
    return add_problem(origin)
  end, function(place, origin)
    local tab, id = place.tab, place.tab.id
    local is_done = false
    async.go(function()
      local values, problem, rounded = values_of(tab, origin, place.row)
      is_done = true
      if not values then
        refuse(problem)
      elseif not tab.closed and tab.id == id and add(tab, values) then
        local row = tab.count + #tab.edits.new
        if rounded then
          tab.problems[row] = {
            lines = {
              ('   ! %s is rounded here, and the database doesn\'t say more. Look at it before you save'):format(rounded),
            },
          }
          refresh(tab)
        end
        local wanted = first_needed(tab, origin, values)
        if wanted and origin.columns[wanted].unset == 'needed' then
          results().go_to_cell(tab, row, wanted)
        end
      end
    end)
    util.hold(function()
      return is_done
    end)
  end)
end

--- Marks rows as deleted, or takes the marks away if all of them have one. New rows just go. Without
--- `first` and `last`, so many rows from the cursor on. `is_again`: it only ever marks.
function M.delete(first, last, count, is_again)
  local here = not first and count and count > 1 and results().place()
  if here then
    first, last = here.row, here.row + count - 1
  end
  local place = M.place_for(first and { first, last } or nil)
  with_origin(place, function(_, origin)
    if not place.row then
      return 'there is no row here'
    end
    -- One that isn't in the database yet just goes.
    if not place.selected and place.row > place.tab.count then
      return nil
    end
    return rows_problem(origin)
  end, function()
    local tab = place.tab
    local from, to = unpack(place.selected or { place.row, place.row })
    from, to = math.max(1, from), math.min(to, tab.count + M.new_rows(tab))
    if to < from then
      return
    elseif to - from >= MOST then
      util.warn(('more than %s rows can\'t be saved at once. A `delete` can do it'):format(util.count(MOST)))
      return
    end
    local are_marked = tab.edits ~= nil
    for row = from, math.min(to, tab.count) do
      are_marked = are_marked and tab.edits.deleted[row] == true
    end
    if is_again and are_marked and to <= tab.count then
      util.say(from == to and 'this row is marked as deleted already' or 'these rows are marked as deleted already')
      return
    elseif to > tab.count or not are_marked then
      last_change = { deleted = to - from + 1 }
    end
    local before = remember(tab)
    local edits = tab.edits
    for row = from, math.min(to, tab.count) do
      edits.deleted[row] = not are_marked or nil
    end
    for row = to, math.max(from, tab.count + 1), -1 do
      table.remove(edits.new, row - tab.count)
    end
    forgive_changed(tab, before)
    refresh(tab)
  end)
end

--- The first place where two states differ, so that one sees what `u` has done.
local function where(tab, one, other)
  local function differs(row)
    return one.deleted[row] ~= other.deleted[row] or not vim.deep_equal(one.cells[row], other.cells[row])
  end
  local first
  for _, state in ipairs({ one, other }) do
    for _, rows in ipairs({ state.cells, state.deleted }) do
      for row in pairs(rows) do
        if differs(row) and (not first or row < first) then
          first = row
        end
      end
    end
  end
  if first then
    local before, after = one.cells[first] or {}, other.cells[first] or {}
    for column in ipairs(tab.grid.columns) do
      if before[column] ~= after[column] then
        return first, column
      end
    end
    return first
  end
  for index = 1, math.max(#one.new, #other.new) do
    if not vim.deep_equal(one.new[index], other.new[index]) then
      return tab.count + index
    end
  end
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
  local before = tab.edits or nothing()
  table.insert(tab[to], vim.deepcopy(before))
  tab.edits = state
  tab.turn = tab.turn + 1
  forgive_changed(tab, before)
  -- Before the redraw, which forgets a state without changes.
  local row, column = where(tab, before, state)
  refresh(tab)
  if row and not (place.row == row) then
    results().go_to_row(tab, row)
    results().go_to_cell(tab, row, column)
  end
end

function M.undo()
  step('undo', 'redo', 'there is nothing to undo here. What is saved stays saved')
end

function M.redo()
  step('redo', 'undo', 'there is nothing to do again here')
end

-- Saving

--- Forgets all changes, for good.
local function clear(tab)
  tab.turn = tab.turn + 1
  tab.edits, tab.undo, tab.redo = nil, {}, {}
  tab.problems, tab.overwrites, tab.vanished = {}, {}, {}
end

--- New values of a row as the engine wants them.
local function values_to_send(tab, its)
  local found = {}
  for column in ipairs(tab.grid.columns) do
    if its[column] ~= nil then
      table.insert(found, { column = column - 1, value = its[column] })
    end
  end
  return found
end

--- What the user has made of a row and not saved yet.
function M.unsaved_of(tab, row)
  local edits = tab.edits
  return values_to_send(tab, edits and (row > tab.count and edits.new[row - tab.count] or edits.cells[row]) or {})
end

--- The changes as the engine wants them, and the row on the screen of each.
local function changes_of(tab)
  local list, rows = {}, {}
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
        or { kind = 'update', row = row - 1, values = values_to_send(tab, tab.edits.cells[row]) }
    )
  end
  for index, its in ipairs(tab.edits.new) do
    table.insert(rows, tab.count + index)
    table.insert(list, { kind = 'insert', values = values_to_send(tab, its) })
  end
  return list, rows
end

--- Forgets changes to values that the database has by now, because another program has written the same.
local function forget_same(tab)
  local edits = tab.edits
  for row, its in pairs(edits and edits.cells or {}) do
    for column, value in pairs(its) do
      if results().cell_of(tab, row, column) == value then
        its[column] = nil
      end
    end
    edits.cells[row] = next(its) and its or nil
  end
  if edits then
    refresh(tab)
  end
end

--- What to do about a value that somebody else has changed.
local function way_out(problem, is_deleted_here)
  local key = keys.first('results', 'revert')
  if problem.gone then
    return key and ('%s drops your change'):format(key) or nil
  elseif #(problem.theirs or {}) == 0 then
    return nil
  end
  return is_deleted_here and ('`:w` again deletes the row all the same' .. (key and (', %s keeps it'):format(key) or ''))
    or '`:w` again writes yours over it' .. (key and (', %s takes theirs'):format(key) or '')
end

--- Notes at each row why it can't be saved. Returns the first reason.
local function note_problems(tab, list, rows)
  tab.problems = {}
  local window = results().window_of(tab)
  local room = math.max(30, (window and vim.api.nvim_win_get_width(window) or vim.o.columns) - 8)
  local first
  for _, problem in ipairs(list) do
    util.without_null(problem)
    local row = rows[problem.change + 1] or rows[1]
    local lines = tab.problems[row] and tab.problems[row].lines or {}
    for index, line in ipairs(util.wrap(problem.message, room)) do
      table.insert(lines, (index == 1 and '   ! ' or '     ') .. line)
    end
    local reason = problem.message
    if problem.error then
      util.without_null(problem.error)
      reason = util.one_line(problem.error.message)
      for _, text in ipairs({ problem.error.message, problem.error.detail, problem.error.hint }) do
        vim.list_extend(lines, vim.tbl_map(function(line)
          return '    ' .. line
        end, util.quoted(table.concat(util.wrap(text, room), '\n'))))
      end
    end
    local way = way_out(problem, tab.edits.deleted[row])
    if way then
      table.insert(lines, '     ' .. way)
    end
    if problem.gone then
      tab.vanished[row] = true
    end
    for _, its in ipairs(problem.theirs or {}) do
      tab.overwrites[row] = tab.overwrites[row] or {}
      tab.overwrites[row][its.column + 1] = its.value == nil and vim.NIL or its.value
    end
    tab.problems[row] = { lines = lines, column = tab.problems[row] and tab.problems[row].column or problem.column and problem.column + 1 }
    if not first or row < first.row then
      first = { row = row, column = problem.column and problem.column + 1, message = reason }
    end
  end
  refresh(tab)
  if first then
    results().go_to_cell(tab, first.row, first.column)
    results().make_room(tab, #tab.problems[first.row].lines)
  end
  return first and first.message or 'the engine doesn\'t say why'
end

--- A message that fits into the line at the bottom. A longer one would cover rows, and what it says
--- stands at the row already.
local function warn_briefly(text)
  util.warn(util.shorten(text, math.max(40, vim.o.columns - 40)))
end

local function in_quotes(value, limit)
  if value == nil or value == vim.NIL then
    return 'null'
  end
  local text = type(value) == 'table' and value.cut or value
  return ('\'%s\''):format(util.shorten(util.one_line(text), limit))
end

--- What a change overwrites that somebody else has written since the rows were read.
local function lost_values(tab, row)
  local list = {}
  for column, value in vim.spairs(tab.overwrites[row] or {}) do
    local its = tab.edits.cells[row] or {}
    if tab.edits.deleted[row] or its[column] ~= nil and its[column] ~= value then
      table.insert(list, { column = column, value = value })
    end
  end
  return list
end

--- A few values of a row that goes, because its key says little.
local function row_in_words(tab, row, room)
  local parts = {}
  for column, its in ipairs(tab.origin.columns) do
    local value = results().cell_of(tab, row, column)
    local is_key = vim.list_contains(tab.origin.key, column - 1)
    if its.source and not is_key and value ~= nil and value ~= vim.NIL and value ~= '' then
      table.insert(parts, util.shorten(util.one_line(type(value) == 'table' and value.cut or value), 30))
    end
  end
  return util.shorten(table.concat(parts, ' · '), room)
end

local ENDS = { ['\n'] = 'a line break', ['\r'] = 'a carriage return', ['\t'] = 'a tab', [' '] = 'a space' }

--- What nobody would see about the new values of a change.
local function hidden_ends(tab, row)
  local its = row > tab.count and tab.edits.new[row - tab.count] or not tab.edits.deleted[row] and tab.edits.cells[row] or {}
  local list = {}
  for column in ipairs(tab.grid.columns) do
    local value = its[column]
    if has_new_end(value, row <= tab.count and results().cell_of(tab, row, column) or nil) then
      table.insert(list, ('`%s` ends with %s'):format(tab.grid.columns[column].name, ENDS[value:sub(-1)] or 'a blank'))
    end
  end
  return list
end

--- What the changed rows get, by column, so that one slip in many rows shows: `qty: '5' in 198 rows,
--- '55' in 1 row`. The second result tells whether a value comes more than once.
local function by_column(tab, rows)
  local texts, repeats = {}, false
  for column, its in ipairs(tab.grid.columns) do
    local count, values, order = {}, 0, {}
    local all = 0
    for _, row in ipairs(rows) do
      local value = row <= tab.count and not tab.edits.deleted[row] and (tab.edits.cells[row] or {})[column]
      if value then
        local shown = in_quotes(value, 24)
        if value ~= vim.NIL and util.width(util.one_line(value)) > 24 then
          -- Two long texts can begin in the same way.
          shown = shown .. '\0' .. value
        end
        all = all + 1
        if not count[shown] then
          count[shown], values = 0, values + 1
          table.insert(order, shown)
        end
        count[shown] = count[shown] + 1
        repeats = repeats or count[shown] > 1
      end
    end
    if all > 0 then
      local parts = {}
      if values > 1 and values == all and all > 3 then
        parts = { ('%s, each another value'):format(util.many(all, 'row')) }
      else
        local place = {}
        for index, shown in ipairs(order) do
          place[shown] = index
        end
        table.sort(order, function(one, other)
          if count[one] ~= count[other] then
            return count[one] > count[other]
          end
          return place[one] < place[other]
        end)
        for index, shown in ipairs(order) do
          if index > 5 and values > 6 then
            table.insert(parts, ('%s others'):format(util.count(values - 5)))
            break
          end
          table.insert(parts, ('%s in %s'):format(shown:gsub('%z.*$', ''), util.many(count[shown], 'row')))
        end
      end
      table.insert(texts, ('%s: %s'):format(its.name, table.concat(parts, ', ')))
    end
  end
  return texts, repeats
end

--- The values of a new row, each with its name, because names and values are far apart in the SQL.
local function new_row_in_words(tab, row)
  local its, parts = tab.edits.new[row - tab.count], {}
  for column, about in ipairs(tab.grid.columns) do
    if its[column] ~= nil then
      table.insert(parts, ('%s: %s'):format(about.name, in_quotes(its[column], 40)))
    end
  end
  return table.concat(parts, ' · ')
end

--- What the question shows. With `is_whole`, no value is shortened. `renewed`: the connection has
--- ended since the user has agreed.
local function describe(order, tab, found, rows, is_whole, renewed)
  local table_name = (tab.origin.table or tab.origin.addsTo).relation
  local room = math.max(40, math.floor(vim.o.columns * 0.9) - 4)
  local lines, marks, is_shortened = {}, {}, false
  local function say(text, group, margin)
    for _, line in ipairs(util.wrap(text, room - #(margin or ''))) do
      table.insert(lines, (margin or '') .. line)
      if group then
        marks[#lines] = { { 0, #lines[#lines], group } }
      end
    end
  end
  if order.rules.production then
    say('This changes the production database:', 'QuerentWarning')
  end
  if type(renewed) == 'table' then
    local names = {}
    for _, problem in ipairs(renewed) do
      local its = tab.grid.columns[(problem.column or 0) + 1]
      names[('`%s`'):format(its.name)] = true
    end
    say(
      ('Nothing was saved yet. What is written for %s means what the settings of this session say, and they can be others than when these rows were read: a time without its zone is one in the time zone of now. Look at it once more.'):format(
        table.concat(vim.tbl_keys(names), ', ')
      ),
      'QuerentWarning'
    )
  elseif renewed then
    say(
      'The connection had ended, and nothing was saved. Now this runs in a new session: what was set in the old one, such as a time zone, is gone. Look at it once more.',
      'QuerentWarning'
    )
  end
  say(('%s of %s on %s: %s'):format(util.many(#found.statements, 'row'), table_name, order.connection, M.summary(tab)))
  local overwritten = 0
  for _, row in ipairs(rows) do
    overwritten = overwritten + (#lost_values(tab, row) > 0 and 1 or 0)
  end
  if overwritten > 0 then
    say(
      #rows == 1 and 'It overwrites what somebody else has changed since these rows were read.'
        or overwritten == 1 and 'One of them overwrites what somebody else has changed since these rows were read.'
        or ('%d of them overwrite what somebody else has changed since these rows were read.'):format(overwritten),
      'QuerentWarning'
    )
  end
  local changed = M.count(tab)
  -- A change that makes no statement counts nowhere.
  local with = vim.tbl_map(function(statement)
    return rows[statement.change + 1]
  end, found.statements)
  local texts, repeats = by_column(tab, with)
  if changed >= 10 or repeats then
    for _, text in ipairs(texts) do
      say(text, 'QuerentInfo', '  ')
    end
  end
  local was_one_line = false
  for _, statement in ipairs(found.statements) do
    local begin = #lines
    table.insert(lines, '')
    local row = rows[statement.change + 1]
    if row > tab.count and #vim.tbl_keys(tab.edits.new[row - tab.count]) > 2 then
      say(new_row_in_words(tab, row), 'QuerentDim', '    ')
    end
    local its_lines, its_marks, was_shortened = sql.show(statement, is_whole)
    is_shortened = is_shortened or was_shortened
    for index, line in ipairs(its_lines) do
      table.insert(lines, line)
      marks[#lines] = its_marks[index]
    end
    if row <= tab.count and tab.edits.deleted[row] then
      local words = row_in_words(tab, row, room - 6)
      if words ~= '' then
        say(words, 'QuerentDim', '    ')
      end
    end
    for _, its in ipairs(lost_values(tab, row)) do
      say(
        ('! %s, which somebody else has put into `%s`, gets lost'):format(in_quotes(its.value, 60), tab.grid.columns[its.column].name),
        'QuerentError',
        '    '
      )
    end
    for _, text in ipairs(hidden_ends(tab, row)) do
      say(text, 'QuerentWarning', '    ')
    end
    local is_one_line = #lines == begin + 2 and util.width(lines[#lines]) <= room
    if is_one_line and was_one_line then
      -- Many short ones are easier to compare without gaps.
      table.remove(lines, begin + 1)
      marks[begin + 1], marks[begin + 2] = marks[begin + 2], nil
    end
    was_one_line = is_one_line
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
  return lines, marks, is_shortened
end

--- Shows the statements and asks. Returns whether the user agrees. What is shown is what runs: where
--- an old value is shortened, it says so, and a key shows all of it.
local function agree(order, tab, found, rows, renewed)
  local production = order.rules.production
  local is_whole = false
  while true do
    local lines, marks, is_shortened = describe(order, tab, found, rows, is_whole, renewed)
    local choices = {
      {
        key = 'y',
        text = order.session.transaction == 'open' and 'Yes, do it in the open transaction'
          or 'Yes, save it on ' .. order.connection,
        value = 'yes',
      },
    }
    if is_shortened then
      table.insert(choices, { key = 'f', text = 'Show the old values in full', value = 'full' })
    end
    local answer = wait(function(done)
      ask({
        title = (production and 'PRODUCTION: ' or 'Save on ') .. order.connection,
        lines = lines,
        marks = marks,
        choices = choices,
        no = 'No, go on editing',
        danger = production,
      }, done)
    end)
    if answer ~= 'full' then
      return answer == 'yes'
    end
    is_whole = true
  end
end

--- A value with more letters, or all of them together, would make a large request. Nobody judges it.
local LONGEST_TO_JUDGE, MOST_TO_JUDGE = 10000, 200000

--- The words in the names of the columns and in the values of some rows, as they were and as they will
--- be. Only letters, digits and `_`, so nothing in them can end a text in quotes. Returns nothing when
--- a part is missing or too long.
local function words_of(tab, rows)
  local found, seen, size = {}, {}, 0
  local function add(value)
    if value == nil or value == vim.NIL then
      return true
    elseif type(value) == 'table' or #tostring(value) > LONGEST_TO_JUDGE then
      -- A table is the beginning of a long value.
      return false
    end
    local words = tostring(value)
      :gsub('\\x(%x%x)', function(code)
        local byte = tonumber(code, 16)
        return byte > 32 and byte < 127 and string.char(byte) or ' '
      end)
      :gsub('[^%w_\128-\255]+', ' ')
    if not seen[words] then
      seen[words] = true
      size = size + #words + 1
      table.insert(found, words)
    end
    return size <= MOST_TO_JUDGE
  end
  for column, its in ipairs(tab.grid.columns) do
    -- The statement can give it another name than the table does.
    local origin = tab.origin and tab.origin.columns[column]
    local source = origin and origin.source
    if not add(its.name) or not add(source and source.column) then
      return nil
    end
  end
  for _, row in ipairs(rows) do
    local is_new = row > tab.count
    local before = is_new and {} or results().cells(tab, row)
    local after = is_new and tab.edits.new[row - tab.count] or tab.edits.cells[row] or {}
    if not before then
      return nil
    end
    for column in ipairs(tab.grid.columns) do
      if not add(before[column]) or not add(after[column]) then
        return nil
      end
    end
  end
  return table.concat(found, ' ')
end

--- Whether a password could be in the changes of some rows. In a table of settings, the word for it is
--- in another column of the row, or in the statement that has read it. Whatever can't be judged counts
--- as one: that costs only the text of an entry.
local function is_secret(order, tab, rows, text)
  local words = not tab.secret and words_of(tab, rows)
  if not words then
    return true
  end
  local function asks(what, count)
    local answer = client.request('querent/statements', { connection = order.connection, text = what }, { quiet = true })
    return not answer
      or #answer.statements == 0
      or count and #answer.statements ~= count
      or vim.iter(answer.statements):any(function(statement)
        return statement.secret
      end)
  end
  return asks(text) or asks(("select '%s'"):format(words), 1)
end

--- The statements of a save as one entry for the history.
local function for_history(order, tab, rows, found)
  local text = table.concat(
    vim.tbl_map(function(statement)
      return statement.text
    end, found.statements),
    ';\n'
  )
  return { text = text, secret = is_secret(order, tab, rows, text), is_from_rows = true }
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
  for _, row in ipairs(rows) do
    if tab.vanished[row] then
      local key = keys.first('results', 'revert')
      results().go_to_cell(tab, row)
      util.warn('not saved: this row isn\'t in the table any more.' .. (key and (' %s drops your change'):format(key) or ''))
      return false
    end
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
    warn_briefly('not saved: ' .. note_problems(tab, found.problems, rows))
    return false
  elseif tab.version ~= found.version then
    util.warn(('`%s` has been changed since these rows were read, so nothing was saved. Run the statement again'):format(order.connection))
    return false
  elseif #found.statements == 0 then
    clear(tab)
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
  local answer, renewed
  history.prepare(order.connection)
  local noted = history.is_on(order.connection) and for_history(order, tab, rows, found)
  -- Once more only when the connection has ended before anything was saved, and something had been set
  -- in it that could give the same statements another meaning.
  repeat
    local was_renewed = renewed
    if not agree(order, tab, found, rows, was_renewed) then
      util.say('nothing was saved')
      return false
    end
    local why = stopped(order)
    if why or tab.closed or tab.id ~= id or tab.turn ~= turn then
      util.warn((why or 'the rows have changed meanwhile') .. ', so nothing was saved')
      return false
    end
    session.lost = nil
    tab.is_saving, tab.is_slow = true, nil
    results().show_info(tab)
    local entry = noted and history.begin(order, noted)
    answer, err, renewed = save_in_engine(order, {
      result = id,
      changes = list,
      statements = vim.tbl_map(function(statement)
        return statement.text
      end, found.statements),
      -- The question has said that the settings can be others.
      anySettings = was_renewed ~= nil and was_renewed ~= false,
    })
    if answer and answer.needsSettings then
      renewed = answer.problems
    end
    if entry then
      history.finish_save(entry, session, #found.statements, answer, err, renewed)
    end
    if renewed then
      tab.is_saving = false
      results().show_info(tab)
    end
  until not renewed or tab.closed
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
      results().refill(tab, answer, false)
      forget_same(tab)
    end
    if tab.unsaved == 0 then
      clear(tab)
      tab.unsure = nil
      refresh(tab)
      util.say(results().with_selection('the database has these values by now, so there is nothing left to save.' .. lost))
      return true
    end
    -- Without those of rows that need no change any more.
    local had_problems = #(answer.problems or {}) > 0
    answer.problems = vim.tbl_filter(function(problem)
      local row = rows[problem.change + 1]
      return row == nil or row > tab.count or M.touches(tab, row, row)
    end, answer.problems or {})
    if #(answer.problems or {}) > 0 then
      local reason = note_problems(tab, answer.problems, rows)
      local whole = 'not saved: ' .. reason
      local text = results().with_selection(whole)
      if lost ~= '' then
        util.warn((text == whole and whole .. '.' or text) .. lost)
      elseif text ~= whole then
        -- Both together would cover the reason, which stands at the row.
        warn_briefly('not saved. Please select again')
      else
        warn_briefly(whole)
      end
    elseif had_problems then
      util.warn(results().with_selection('not saved yet: somebody else has written some of these values meanwhile. Save once more for the others.' .. lost))
    else
      local text = answer.error and client.describe({ message = answer.error.message, data = answer.error })
      util.warn(('not saved: %s. %s.%s'):format(text or 'the engine doesn\'t say why', STILL_HERE, lost))
    end
    return false
  end
  local function forget()
    clear(tab)
    tab.unsure, tab.unsaved = nil, 0
    tab.in_transaction = answer.outcome == 'open'
    vim.list_extend(tab.notices, answer.notices)
  end
  results().refill(tab, answer, true, forget)
  events.emit('sessions')
  local commit = '`:Querent commit` keeps the changes, `:Querent rollback` undoes them'
  local text = util.many(#found.statements, 'row')
    .. (answer.outcome == 'saved' and ' saved' or (' changed in the open transaction. ' .. commit))
  if answer.notes then
    text = text .. '. The database has stored something else than you typed: ' .. table.concat(answer.notes, ', ')
  end
  if answer.incomplete and tab.class ~= 'read' then
    text = text .. '. Values from elsewhere are as they were: run the statement again to see them'
  end
  util.say(results().with_selection(text))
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
  elseif why_gone(tab) then
    util.warn(('%s, so they can\'t be saved from here. %s to read and copy'):format(why_gone(tab), STILL_HERE))
    return false
  end
  local session = tab.session
  local order = within or sessions.begin(session)
  if not order then
    util.warn('a statement is still running. Save again when it is over')
    return false
  end
  local ok, worked, again = xpcall(carry_out, debug.traceback, order, tab)
  -- Only now: until the rows are the new ones, a change would be lost with the old ones.
  tab.is_saving = false
  if not tab.closed then
    results().show_info(tab)
  end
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

--- Asks what becomes of the changes in a result before `what` happens, and does nothing yet:
--- whoever says no to a later question has lost nothing. Returns `save`, `discard`, `none` when there
--- are no changes, or nothing when the user wants to stay. Has to be called with `async.go`.
function M.decide(tab, what)
  if tab.unsaved == 0 or tab.closed then
    return 'none'
  end
  results().bring(tab)
  -- The answer is about the changes of this moment, and not about those that come later.
  tab.decided = tab.turn
  return wait(function(done)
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
end

--- Whether the changes are still those that the user has given up. Says so if not.
function M.may_discard(tab)
  if tab.closed or tab.unsaved == 0 or tab.decided == tab.turn then
    return true
  end
  util.warn('the rows have other changes since the question, so nothing was thrown away. Try once more')
  return false
end

--- Throws the changes away, after the last question. Returns whether that was possible.
function M.discard(tab)
  if not M.may_discard(tab) then
    return false
  end
  if not tab.closed and tab.unsaved > 0 then
    clear(tab)
    refresh(tab)
  end
  return true
end

--- Both at once, where no other question can follow. Returns whether `what` may happen.
function M.settle(tab, what)
  local choice = M.decide(tab, what)
  if choice == 'save' then
    return M.save(tab)
  elseif choice == 'discard' then
    return M.discard(tab)
  end
  return choice ~= nil
end

--- What `:edit!` does in a result: takes back all changes, but keeps the rows. Has to be called with
--- `async.go`.
function M.take_all_back(tab)
  local turn = tab.turn
  local is_sure = wait(function(done)
    ask({
      title = 'Take back all changes',
      lines = { ('%s in `%s`, not saved.'):format(M.summary(tab), tab.title) },
      choices = { { key = 'y', text = 'Yes, take them back. The rows stay', value = true } },
      no = 'No, keep them',
    }, done)
  end)
  if is_sure and not tab.closed and tab.unsaved > 0 and may_begin(tab) then
    if tab.turn ~= turn then
      util.warn('the rows have other changes since the question, so nothing was taken back. Try once more')
      return
    end
    local before = tab.edits
    remember(tab)
    tab.edits = nothing()
    forgive_changed(tab, before)
    refresh(tab)
  end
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
