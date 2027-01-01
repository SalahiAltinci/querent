--- Which row a key was meant for, whatever happens until the key takes effect.
---
--- Between a key and its effect there is often a wait: a save has to be over, the engine has to answer,
--- or the user a question. Meanwhile the rows can be read again, and the number of a row can be that of
--- another one. So a key takes hold of its row at once with `M.bind`, and `M.now` says where this row
--- is when it is time. It goes by the key in the database and never by the number. If it isn't
--- certain, there is no answer, and nothing happens.
local async = require('querent.async')
local client = require('querent.client')
local util = require('querent.util')

local M = {}

--- As many as the engine gives at once.
local PAGE = 200
--- In a larger result, only the pages next to where the row was are searched.
local MOST = 5000

--- What identifies a row: the values of its key, or nothing if a part isn't here. With `edits`, as they
--- will be once the changes are saved.
local function key_of(tab, row, edits)
  local origin = tab.origin
  if not origin or #(origin.key or {}) == 0 then
    return nil
  end
  local cells = row <= tab.count and require('querent.results').cells(tab, row)
  local its = edits and (row > tab.count and edits.new[row - tab.count] or edits.cells[row]) or {}
  local key = {}
  for index, at in ipairs(origin.key) do
    local value = its[at + 1]
    if value == nil then
      value = cells and cells[at + 1]
    end
    -- Not the beginning of a long one, and a null is no key.
    if type(value) ~= 'string' then
      return nil
    end
    key[index] = value
  end
  return key
end

--- Takes hold of a row. `M.now` wants the result.
function M.bind(tab, row)
  local is_deleted = tab.edits and tab.edits.deleted[row]
  return {
    tab = tab,
    id = tab.id,
    turn = tab.turn,
    row = row,
    is_new = row > tab.count,
    from_end = row - tab.count,
    key = key_of(tab, row),
    after = not is_deleted and key_of(tab, row, tab.edits) or nil,
    positions = tab.origin and tab.origin.key,
  }
end

local function find_in(rows, first, bound, wanted, best)
  for index, cells in ipairs(rows) do
    local is_same = true
    for part, at in ipairs(bound.positions) do
      is_same = is_same and cells[at + 1] == wanted[part]
    end
    local row = first + index - 1
    -- In a join the same row can be there several times.
    if is_same and (not best or math.abs(row - bound.row) < math.abs(best - bound.row)) then
      best = row
    end
  end
  return best
end

--- Finds the row in another result with the same columns: its `id`, how many rows it has as `count`,
--- and the first of them as `rows`. `is_saved`: the changes of the old one are in it. Returns nothing
--- when the row isn't certainly there. Has to be called with `async.go`.
function M.look_up(bound, result)
  local wanted = bound.key
  if result.is_saved then
    wanted = bound.after
  end
  if not wanted then
    return nil
  end
  local pages = {}
  local last = math.floor(math.max(0, result.count - 1) / PAGE)
  for page = 0, last do
    table.insert(pages, page)
  end
  local expected = math.floor((bound.row - 1) / PAGE)
  table.sort(pages, function(one, other)
    local first, second = math.abs(one - expected), math.abs(other - expected)
    return first < second or first == second and one < other
  end)
  for number, page in ipairs(pages) do
    if result.count > MOST and number > 3 then
      return nil
    end
    local rows, offset = {}, page * PAGE
    local size = math.min(PAGE, result.count - offset)
    if page == 0 and #(result.rows or {}) >= size then
      rows = result.rows
    end
    while #rows < size do
      local answer = client.request('querent/rows', { result = result.id, offset = offset + #rows, limit = size - #rows }, { quiet = true })
      if not answer or #answer.rows == 0 then
        return nil
      end
      rows = vim.list_extend(vim.list_extend({}, rows), answer.rows)
    end
    local found = find_in(rows, offset + 1, bound, wanted)
    if found then
      return found
    end
  end
end

--- Where the row is now, or nothing when that isn't certain. Can wait for the engine a moment.
function M.now(bound)
  local tab = bound.tab
  if tab.closed or tab.gone and tab.id ~= bound.id then
    return nil
  elseif tab.id == bound.id then
    -- The rows of a result never move. Those that aren't in the database do.
    return (not bound.is_new or tab.turn == bound.turn) and bound.row or nil
  end
  local change = tab.renewed_from
  if not change or change.id ~= bound.id then
    -- More than once.
    return nil
  elseif bound.is_new and not change.is_saved then
    return tab.turn == bound.turn and tab.count + bound.from_end or nil
  end
  local found
  local is_done = false
  async.go(function()
    found = M.look_up(bound, {
      id = tab.id,
      count = tab.count,
      rows = tab.chunks[1],
      is_saved = change.is_saved,
    })
    is_done = true
  end)
  local id = tab.id
  util.hold(function()
    return is_done
  end)
  return tab.id == id and not tab.closed and found or nil
end

--- The same for all of them, in their order. Nothing if one is missing.
function M.all_now(list)
  local numbers = {}
  for index, bound in ipairs(list) do
    local row = M.now(bound)
    if not row then
      return nil
    end
    numbers[index] = row
  end
  return numbers
end

return M
