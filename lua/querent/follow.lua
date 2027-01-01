--- Goes from a value to the rows that belong to it by a foreign key, and back again.
---
--- The engine writes the statement, and it runs like one that the user has typed: with the same rights,
--- limits and questions. Nobody has typed it, so it isn't in the history. Its rows get a tab of their
--- own next to the one that they come from.
local async = require('querent.async')
local client = require('querent.client')
local edit = require('querent.edit')
local picker = require('querent.picker')
local util = require('querent.util')

local M = {}

local function results()
  return require('querent.results')
end

--- What a new tab has to know of the one that it comes from. Plain data, because that one can be another
--- by the time somebody goes back.
function M.from(tab)
  return { number = tab.number, sql = tab.sql, connection = tab.connection, title = tab.title }
end

--- The tab that a `from` means, if it is still there.
local function tab_from(tabs, from)
  local same
  for _, tab in ipairs(tabs) do
    if tab.number == from.number then
      return tab
    elseif tab.sql == from.sql and tab.connection == from.connection then
      -- The statement has run again since.
      same = same or tab
    end
  end
  return same
end

--- Where a tab comes from that takes the place of the tabs in `gone`. From an order to its customer, on
--- to the orders and to the customer again is a circle, and the way back leads out of it.
function M.way_back(tabs, tab, gone)
  local from = tab.from
  -- A circle of earlier tabs ends too.
  for _ = 1, #tabs do
    local its = from and tab_from(tabs, from)
    if not its then
      break
    elseif vim.list_contains(gone, its) then
      return its.from
    end
    from = its.from
  end
  return tab.from
end

--- Runs the statement for related rows. Has to be called with `async.go`.
local function open(tab, its)
  if its.text == tab.sql then
    util.say('these are the rows that you are looking at')
    return
  end
  require('querent.record').close()
  for _, other in ipairs(tab.session.tabs) do
    local is_same = other.sql == its.text and other.connection == tab.connection and other.version == tab.version
    if is_same and other.kind == 'rows' and (other.unsaved > 0 or other.editing) then
      -- To run it again would mean to ask what happens to these changes, and somebody only wants to look.
      other.from = M.way_back(tab.session.tabs, { from = M.from(tab) }, { other })
      results().bring(other)
      util.say('these rows are open already, with changes that aren\'t saved')
      return
    end
  end
  local worked = require('querent.run').run(tab.session, {
    text = its.text,
    -- The table alone would be the same for each of its rows.
    title = util.shorten(its.table.name, 18) .. ' ' .. util.shorten(util.one_line(its.condition), 22),
    needs_escapes = its.needsEscapes,
  }, {
    version = tab.version,
    from = M.from(tab),
  })
  if worked then
    -- Nobody has typed it, so this is where they see it.
    util.say(util.one_line(its.text))
  end
end

--- `→ customers.id`, `← orders.customer_id`. With the schema where the table is in another one.
local function parts_of(its, schema)
  local name = (its.table.schema ~= schema and its.table.schema .. '.' or '') .. its.table.name
  return {
    { its.pointsHere and '← ' or '→ ', 'QuerentKey' },
    { ('%s.%s'):format(name, table.concat(its.columns, ', ')) },
    { its.pointsHere and '  points here' or '  this value points there', 'QuerentDim' },
  }
end

--- Whether the file of a result has another connection by now. Says so, because nothing that belongs to
--- these rows is there.
function M.is_elsewhere(tab)
  if tab.connection == tab.session.connection then
    return false
  end
  util.warn(
    ('these rows are from %s, but the file has the connection %s now'):format(
      tab.connection,
      tab.session.connection
    )
  )
  return true
end

--- Whether the engine has ended since a result came. Says so: another one doesn't know these rows, and can
--- give their number to others.
function M.is_gone(tab)
  if tab.gone then
    util.warn('the engine has ended since, and with it what it knew about these rows. Run the statement again')
  end
  return tab.gone == true
end

--- Lets whoever types on without waiting mean the rows that come.
local function hold(is_over, window)
  util.hold(function()
    local now = vim.api.nvim_get_current_win()
    return is_over() or now ~= window and util.is_float(now)
  end)
end

--- Goes to the row that the value under the cursor points to, or to those that point to it.
function M.follow()
  local place = results().place()
  if not place then
    return
  end
  local tab, row, column = place.tab, place.row, place.column
  if M.is_gone(tab) or M.is_elsewhere(tab) then
    return
  end
  local values = edit.unsaved_of(tab, row)
  local window, is_over = vim.api.nvim_get_current_win(), false
  util.clear_message()
  async.go(function()
    local answer, err = client.request('querent/follow', {
      result = tab.id,
      row = row <= tab.count and row - 1 or nil,
      column = column - 1,
      values = #values > 0 and values or nil,
    })
    if not answer then
      util.warn(client.describe(err))
    elseif #answer.related == 0 then
      util.say(answer.problem)
    elseif #answer.related == 1 then
      open(tab, answer.related[1])
    else
      local items = vim.tbl_map(function(its)
        local parts = parts_of(its, answer.source.schema)
        return { text = parts[2][1], parts = parts, its = its }
      end, answer.related)
      picker.pick({
        title = ('Rows that belong to this %s'):format(answer.source.column),
        items = items,
        nothing = 'No table has this name.',
      }, function(item)
        if item and not tab.closed then
          local has_come = false
          async.go(function()
            open(tab, item.its)
            has_come = true
          end)
          hold(function()
            return has_come
          end, vim.api.nvim_get_current_win())
        end
      end)
    end
    is_over = true
  end)
  hold(function()
    return is_over
  end, window)
end

--- Goes back to the result from which somebody has come here.
function M.back()
  local tab = results().tab_of(vim.api.nvim_get_current_buf())
  if not tab then
    return
  elseif not tab.from then
    util.say('nobody has come here from another result')
    return
  end
  local origin = tab_from(tab.session.tabs, tab.from)
  if origin then
    util.clear_message()
    results().bring(origin)
  else
    util.say(('the result of `%s` is closed'):format(tab.from.title))
  end
end

return M
