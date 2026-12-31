--- The list of connections, and everything that changes it.
local async = require('querent.async')
local client = require('querent.client')
local events = require('querent.events')
local picker = require('querent.picker')
local terminal = require('querent.terminal')
local util = require('querent.util')

local M = {}

--- Each has a `name`. `rules` are missing while the key is locked and for a broken file, which
--- has a `problem` instead. Nothing before the first answer.
M.list = nil
M.locked = false
--- Why there is no list.
M.problem = nil

local KINDS = {
  postgres = 'PostgreSQL',
  oracle = 'Oracle',
  mysql = 'MySQL',
  sqlite = 'SQLite',
  redis = 'Redis',
  demo = 'demo',
}

--- Asks the engine for the list. Has to be called with `async.go`, like everything here that
--- isn't about what is known already.
function M.load()
  local answer, err = client.request('querent/connections', vim.empty_dict(), { quiet = true })
  if answer then
    M.list, M.locked, M.problem = answer.connections, answer.locked, nil
  else
    M.problem = client.describe(err)
  end
  events.emit('connections')
  return M.list, M.problem
end

function M.get(name)
  for _, connection in ipairs(M.list or {}) do
    if connection.name == name then
      return connection
    end
  end
end

function M.is_production(name)
  local connection = M.get(name)
  return connection ~= nil and connection.rules ~= nil and connection.rules.production
end

--- Pieces of text with their highlight group that say what a connection is.
function M.marks(connection)
  local rules = connection.rules
  if connection.problem then
    return { { 'can\'t be read', 'QuerentError' } }
  elseif not rules then
    return { { 'locked', 'QuerentDim' } }
  end
  local parts = {}
  if rules.production then
    table.insert(parts, { ' PRODUCTION ', 'QuerentProduction' })
    table.insert(parts, { ' ' })
  end
  table.insert(parts, { KINDS[rules.kind] or rules.kind, 'QuerentDim' })
  if rules.access == 'read-only' then
    table.insert(parts, { ' read-only', 'QuerentDim' })
  end
  return parts
end

local unlocking

--- Lets the user open the SSH key. Returns whether it is open. Several that need it at the same
--- time share one window.
function M.unlock()
  if unlocking then
    return async.wait(function(done)
      table.insert(unlocking, done)
    end)
  end
  unlocking = {}
  local worked = terminal.querent({ 'unlock' }, { title = 'Open the SSH key', close = true })
  local others = unlocking
  unlocking = nil
  if worked then
    M.load()
  end
  for _, done in ipairs(others) do
    done(worked)
  end
  return worked
end

--- Lets the user choose a connection. Returns its name.
function M.pick(title, current)
  M.load()
  if not M.list then
    util.warn(M.problem)
    return nil
  end
  local items, selected, widest = {}, nil, 0
  for _, connection in ipairs(M.list) do
    widest = math.max(widest, #connection.name)
  end
  for _, connection in ipairs(M.list) do
    local is_current = connection.name == current
    if is_current then
      selected = #items + 1
    end
    local parts = {
      { is_current and '● ' or '  ', 'QuerentKey' },
      { connection.name .. (' '):rep(widest + 2 - #connection.name) },
    }
    vim.list_extend(parts, M.marks(connection))
    table.insert(items, { text = connection.name, parts = parts, connection = connection })
  end
  local add = { text = 'add a connection', parts = { { '+ Add a connection', 'QuerentDim' } } }
  table.insert(items, add)
  local item = async.wait(function(done)
    picker.pick({ title = title, items = items, selected = selected }, done)
  end)
  if item == add then
    return M.add()
  elseif not item then
    return nil
  elseif item.connection.problem then
    util.warn(item.connection.problem)
    return nil
  end
  return item.connection.name
end

local function ask_name(question, default)
  local name = async.wait(function(done)
    vim.ui.input({ prompt = question, default = default }, done)
  end)
  name = vim.trim(name or '')
  return name ~= '' and name or nil
end

--- Returns the name if it was added.
function M.add(name)
  name = name or ask_name('Name of the new connection: ')
  if not name then
    return nil
  end
  local worked = terminal.querent({ 'connection', 'add', name }, { title = 'Add ' .. name })
  M.load()
  return worked and name or nil
end

function M.edit(name)
  if terminal.querent({ 'connection', 'edit', name }, { title = 'Change ' .. name }) then
    M.load()
    events.emit('catalog', name)
  end
end

function M.rename(old, new)
  new = new or ask_name(('New name for %s: '):format(old), old)
  if not new or new == old then
    return
  end
  if terminal.querent({ 'connection', 'rename', old, new }, { title = 'Rename ' .. old, close = true }) then
    require('querent.memory').rename(old, new)
    require('querent.consoles').rename(old, new)
    require('querent.buffers').rename(old, new)
    M.load()
  end
end

function M.remove(name)
  if terminal.querent({ 'connection', 'remove', name }, { title = 'Delete ' .. name }) then
    M.load()
  end
end

function M.test(name)
  terminal.querent({ 'connection', 'test', name }, { title = 'Test ' .. name })
  M.load()
end

return M
