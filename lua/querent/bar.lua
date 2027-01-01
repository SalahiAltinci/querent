--- The bar at the top of a window: the connection, the tabs, and what is going on. Neovim calls
--- the functions here for each redraw, so they only put together what is known.
local util = require('querent.util')

local M = {}

--- A `%` has a meaning in this kind of text.
local function escape(text)
  return (text:gsub('%%', '%%%%'))
end

local function paint(group, text)
  return ('%%#%s#%s'):format(group, escape(text))
end

--- Makes a part that can be clicked. `name` is a function of this module.
local function clickable(name, number, text)
  return ('%%%d@v:lua.require\'querent.bar\'.%s@%s%%X'):format(number, name, text)
end

--- Puts tabs into `room` columns. The current one is always there, then its neighbors, as many
--- as fit. Behind an arrow is the number of those that don't.
---
--- Each tab has `parts`, pairs of a text and a highlight group, `short` parts for when not all tabs
--- fit, and the `number` for `click` and `close`, the names of functions of this module.
local function tabs(list, current, room, click, close)
  if #list == 0 then
    return ''
  end
  local widths, all = {}, 0
  local function measure()
    all = 0
    for index, tab in ipairs(list) do
      local width = 2
      for _, part in ipairs(tab.parts) do
        width = width + util.width(part[1])
      end
      widths[index] = width + (index == current and 2 or 0)
      all = all + widths[index]
    end
  end
  measure()
  if all > room then
    -- Whatever can be left out makes room for more tabs.
    for _, tab in ipairs(list) do
      tab.parts = tab.short or tab.parts
    end
    measure()
  end
  --- Whether one of the tabs that don't fit has an open transaction.
  local function is_open(from, to)
    for index = from, to do
      if list[index].open then
        return true
      end
    end
    return false
  end
  -- Room for the arrows with their numbers.
  local function arrows(first, last)
    return (first > 1 and #tostring(first - 1) + 3 + (is_open(1, first - 1) and 3 or 0) or 0)
      + (last < #list and #tostring(#list - last) + 3 + (is_open(last + 1, #list) and 3 or 0) or 0)
  end
  local first, last, used = current, current, widths[current]
  if used + arrows(first, last) > room then
    -- The name of this one is worth more than how many others there are.
    arrows = function()
      return 0
    end
  end
  while used <= room do
    local grown = false
    if last < #list and used + widths[last + 1] + arrows(first, last + 1) <= room then
      last = last + 1
      used = used + widths[last]
      grown = true
    end
    if first > 1 and used + widths[first - 1] + arrows(first - 1, last) <= room then
      first = first - 1
      used = used + widths[first]
      grown = true
    end
    if not grown then
      break
    end
  end
  local texts = {}
  if arrows(first, last) > 0 and first > 1 then
    local arrow = paint('QuerentTab', (' ‹%d '):format(first - 1))
      .. (is_open(1, first - 1) and paint('QuerentTabOpen', 'Tx ') or '')
    table.insert(texts, clickable(click, list[first - 1].number, arrow))
  end
  for index = first, last do
    local tab = list[index]
    local is_current = index == current
    local base = is_current and 'QuerentTabCurrent' or 'QuerentTab'
    local text = paint(base, ' ')
    local left = room - arrows(first, last) - 4
    for _, part in ipairs(tab.parts) do
      -- Only a current tab that is alone can be too wide.
      local short = util.shorten(part[1], math.max(1, left))
      left = left - util.width(short)
      if left >= 0 and short ~= '' then
        text = text .. paint((part[2] or base) .. (part[2] and is_current and 'Current' or ''), short)
      end
    end
    text = clickable(click, tab.number, text .. paint(base, ' '))
    if is_current then
      text = text .. clickable(close, tab.number, paint(base, '× '))
    end
    table.insert(texts, text)
  end
  if arrows(first, last) > 0 and last < #list then
    local arrow = (is_open(last + 1, #list) and paint('QuerentTabOpen', ' Tx') or '')
      .. paint('QuerentTab', (' %d› '):format(#list - last))
    table.insert(texts, clickable(click, list[last + 1].number, arrow))
  end
  return table.concat(texts)
end

local function hint(place, name, text)
  local config = require('querent.config')
  local key = config.options.hints and require('querent.keys').first(place, name)
  return key and ('%s %s '):format(key, text) or ''
end

--- What a session is doing, as pairs of a text and a group.
local function activity(session)
  local parts = {}
  local running = session.order and session.order.running
  if running then
    local seconds = (vim.uv.hrtime() - running.started) / 1000000000
    local time = seconds >= 1 and (' %d s'):format(seconds) or ''
    local cancel = hint('sql', 'cancel', 'cancels'):gsub('%s+$', '')
    local how = session.order.cancelled and 'cancelling' .. time
      or 'running' .. time .. (seconds >= 1 and cancel ~= '' and ', ' .. cancel or '')
    table.insert(parts, { (' %s '):format(how), 'QuerentBusy' })
  end
  if session.transaction == 'open' then
    table.insert(parts, { ' transaction open ', 'QuerentTransaction' })
  elseif session.transaction == 'failed' then
    table.insert(parts, { ' transaction failed, roll back ', 'QuerentTransaction' })
  elseif session.lost then
    table.insert(parts, { ' transaction lost ', 'QuerentTransaction' })
  end
  local unsaved = 0
  local results = require('querent.results')
  local window = results.window()
  local shown = window and results.tab_of(vim.api.nvim_win_get_buf(window))
  for _, tab in ipairs(session.tabs) do
    -- The one on the screen says it itself.
    unsaved = unsaved + (tab == shown and 0 or tab.unsaved)
  end
  if unsaved > 0 then
    table.insert(parts, { (' %s not saved '):format(util.many(unsaved, 'row')), 'QuerentTransaction' })
  end
  return parts
end

--- For a window with SQL.
function M.sql()
  local buffers = require('querent.buffers')
  local connections = require('querent.connections')
  local window = vim.api.nvim_get_current_win()
  local buffer = vim.api.nvim_win_get_buf(window)
  local state = buffers.state[buffer]
  if not state then
    return buffers.is_bare(buffer) and M.bare() or ''
  end
  local width = vim.api.nvim_win_get_width(window)
  local name = state.session.connection
  local production = connections.is_production(name)
  local rules = connections.rules(name)
  local parts = {}
  if production then
    table.insert(parts, { (' PRODUCTION %s '):format(name), 'QuerentProduction' })
  else
    table.insert(parts, { (' %s '):format(name), 'QuerentConnection' })
  end
  if state.problem then
    local unknown = state.problem == 'locked' and not rules and ', maybe production' or ''
    table.insert(parts, { (' %s%s '):format(state.problem, unknown), 'QuerentTransaction' })
  elseif rules and rules.access == 'read-only' then
    table.insert(parts, { ' read-only ', 'QuerentBar' })
  end
  vim.list_extend(parts, activity(state.session))
  local left, used = '', 0
  for index, part in ipairs(parts) do
    -- The connection has to be whole. The rest leaves room for the current tab.
    local text = index == 1 and part[1] or util.shorten(part[1], math.max(1, width - used - 16))
    local painted = paint(part[2], text)
    left = left .. (index == 1 and clickable('click_connection', buffer, painted) or painted)
    used = used + util.width(text)
  end
  local list, current = {}, 1
  for index, other in ipairs(buffers.tabs()) do
    if other == buffer then
      current = index
    end
    local its = buffers.state[other].session.connection
    local its_production = connections.is_production(its)
    local number = { index .. ' ', 'QuerentTabDim' }
    -- `Tx` as in DataGrip: this one has changes that aren't kept yet.
    local open = buffers.state[other].session.transaction ~= 'idle' and { ' Tx', 'QuerentTabOpen' }
    local title = buffers.title(other)
    -- The text isn't saved, or rows aren't, which belong to this file. They have this mark too.
    local has_rows = #require('querent.session').unsaved(buffers.state[other].session) > 0
    local changed = (vim.bo[other].modified and '+' or '') .. (has_rows and '~' or '')
    local connected = {
      (its_production and ' !' or ' ') .. its,
      its_production and 'QuerentTabProduction' or 'QuerentTabDim',
    }
    local short = { number, { title:gsub('%.sql$', '') .. changed } }
    local parts_of_tab = { number, { title .. changed }, connected }
    if other ~= buffer then
      -- That of the current one is at the left already.
      table.insert(short, connected)
      if open then
        table.insert(short, open)
        table.insert(parts_of_tab, open)
      end
    end
    table.insert(list, {
      number = other,
      parts = parts_of_tab,
      short = short,
      open = open and other ~= buffer,
    })
  end
  local keys = hint('sql', 'help', 'keys')
  if width - used - util.width(keys) < 32 then
    keys = ''
  end
  local base = production and 'QuerentBarProduction' or 'QuerentBar'
  local room = width - used - util.width(keys) - 1
  return left
    .. paint(base, ' ')
    .. tabs(list, current, room, 'click_sql', 'close_sql')
    .. paint(base, '')
    .. '%='
    .. clickable('click_keys', window, paint(production and base or 'QuerentBarDim', keys))
end

--- For a file with SQL that has no connection yet.
function M.bare()
  local key = require('querent.keys').first('sql', 'connection')
  local text = key and ('%s chooses one'):format(key) or '`:Querent connect` chooses one'
  return clickable(
    'click_connection',
    vim.api.nvim_win_get_buf(vim.api.nvim_get_current_win()),
    paint('QuerentBarDim', (' no connection, %s '):format(text))
  ) .. paint('QuerentBar', '')
end

--- For the window with results.
function M.results()
  local results = require('querent.results')
  local window = vim.api.nvim_get_current_win()
  local tab = results.tab_of(vim.api.nvim_win_get_buf(window))
  if not tab then
    return ''
  end
  local width = vim.api.nvim_win_get_width(window)
  local list, current = {}, 1
  for index, other in ipairs(tab.session.tabs) do
    if other == tab then
      current = index
    end
    table.insert(list, {
      number = other.number,
      parts = {
        { index .. ' ', 'QuerentTabDim' },
        { (other.kept and '• ' or '') .. other.title .. require('querent.arrange').mark(other) .. (other.unsaved > 0 and ' ~' or ''), other.kind == 'error' and 'QuerentTabError' or nil },
      },
    })
  end
  local right = results.position(window, tab)
  if util.width(right) > width - 40 then
    right = results.position(window, tab, true)
  end
  if util.width(right) > width - 20 then
    right = ''
  end
  return tabs(list, current, width - util.width(right) - 1, 'click_result', 'close_result')
    .. paint('QuerentBar', '')
    .. '%='
    .. paint('QuerentBarDim', right)
end

--- For the list of connections.
function M.sidebar()
  return paint('QuerentTitle', ' Connections')
    .. paint('QuerentBar', '')
    .. '%='
    .. clickable(
      'click_keys',
      vim.api.nvim_get_current_win(),
      paint('QuerentBarDim', hint('sidebar', 'help', 'keys'))
    )
end

--- Opens the list of connections for the file.
function M.click_connection(buffer)
  require('querent.buffers').connect(buffer)
end

function M.click_keys(window)
  if vim.api.nvim_win_is_valid(window) then
    vim.api.nvim_set_current_win(window)
    require('querent.keys').help(require('querent.util').role(window) or 'sql')
  end
end

function M.click_sql(buffer, _, button)
  if button == 'm' then
    M.close_sql(buffer)
  else
    require('querent.buffers').show(buffer, vim.fn.getmousepos().winid)
  end
end

function M.close_sql(buffer)
  require('querent.buffers').close(buffer)
end

function M.click_result(number, _, button)
  if button == 'm' then
    M.close_result(number)
  else
    require('querent.results').show_number(number)
  end
end

function M.close_result(number)
  require('querent.results').close_number(number)
end

--- Draws all bars again.
function M.redraw()
  if not pcall(vim.api.nvim__redraw, { winbar = true }) then
    vim.cmd.redrawstatus({ bang = true })
  end
end

local timer

--- Counts the seconds while something runs.
function M.tick()
  local running = false
  for _, session in ipairs(require('querent.session').all) do
    running = running or (session.order and session.order.running) ~= nil
  end
  if running and not timer then
    timer = assert(vim.uv.new_timer())
    timer:start(1000, 500, vim.schedule_wrap(function()
      if timer then
        M.redraw()
      end
    end))
  elseif not running and timer then
    timer:close()
    timer = nil
  end
end

for _, event in ipairs({ 'connections', 'sessions' }) do
  require('querent.events').on(event, function()
    M.tick()
    M.redraw()
  end)
end

return M
