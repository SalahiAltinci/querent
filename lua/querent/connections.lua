--- The list of connections, and everything that changes it.
local async = require('querent.async')
local client = require('querent.client')
local events = require('querent.events')
local float = require('querent.float')
local memory = require('querent.memory')
local picker = require('querent.picker')
local sessions = require('querent.session')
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

local told_about_demo = false

--- Somebody who sets `QUERENT_DEMO` to look around finds an engine from before, without it.
local function check_demo()
  local wanted = vim.env.QUERENT_DEMO
  if (wanted ~= '1' and wanted ~= 'test') or told_about_demo or M.get('demo') then
    return
  end
  told_about_demo = true
  util.warn(
    '`QUERENT_DEMO` is set, but the engine that runs was started without it, so there is no connection '
      .. '`demo`. `:Querent stop` ends it, then `:Querent refresh` starts one with the demo.'
  )
end

--- Asks the engine for the list. Has to be called with `async.go`, like everything here that
--- isn't about what is known already.
function M.load()
  local answer, err = client.request('querent/connections', vim.empty_dict(), { quiet = true })
  if answer then
    M.list, M.locked, M.problem = answer.connections, answer.locked, nil
    local known = memory.rules()
    local rules = {}
    for _, connection in ipairs(M.list) do
      -- While the key is locked nobody can read them, so those from the last time count.
      connection.remembered = not connection.rules and known[connection.name] or nil
      rules[connection.name] = connection.rules or known[connection.name]
    end
    if not M.locked then
      if next(known) then
        require('querent.history').look_for_renamed(known, rules)
      end
      memory.set_rules(rules)
    end
  else
    M.problem = client.describe(err)
  end
  events.emit('connections')
  if answer then
    check_demo()
  end
  return M.list, M.problem
end

function M.get(name)
  for _, connection in ipairs(M.list or {}) do
    if connection.name == name then
      return connection
    end
  end
end

--- What is known about a connection, maybe only from the last time that the key was open.
function M.rules(name)
  local connection = M.get(name)
  if connection then
    return connection.rules or connection.remembered
  end
  return memory.rules()[name]
end

function M.is_production(name)
  local rules = M.rules(name)
  return rules ~= nil and rules.production == true
end

--- Pieces of text with their highlight group that say what a connection is.
function M.marks(connection)
  local rules = connection.rules or connection.remembered
  if connection.problem then
    return { { 'can\'t be read', 'QuerentError' } }
  elseif not rules then
    return { { 'locked, maybe production', 'QuerentWarning' } }
  end
  local parts = {}
  if rules.production then
    table.insert(parts, { ' PRODUCTION ', 'QuerentProduction' })
    table.insert(parts, { ' ' })
  end
  -- What tells more comes first, because the end is cut where there is little room.
  if connection.via then
    table.insert(parts, { 'via ' .. util.one_line(connection.via) .. ' ', 'QuerentDim' })
  end
  table.insert(parts, { KINDS[rules.kind] or rules.kind, 'QuerentDim' })
  if rules.access == 'read-only' then
    table.insert(parts, { ' read-only', 'QuerentDim' })
  end
  if not connection.rules then
    table.insert(parts, { ' locked', 'QuerentDim' })
  end
  return parts
end

local unlocking
--- The same for the key.
local unlocked

--- Lets the user open the SSH key. Returns whether it is open. Several that need it at the same
--- time share one window. `name` is the connection that somebody wants to use, and `since` when the
--- request that has failed was sent.
function M.unlock(name, since)
  if unlocked and since and since < unlocked.at then
    return unlocked.worked
  elseif unlocking then
    return async.wait(function(done)
      table.insert(unlocking, done)
    end)
  end
  unlocking = {}
  local key = vim.env.QUERENT_SSH_KEY or '~/.ssh/id_ed25519'
  local worked = terminal.querent({ 'unlock' }, {
    title = 'Open the SSH key ' .. vim.fn.fnamemodify(key, ':~'),
    footer = (name and ('To open the connection %s. '):format(name) or '') .. 'Ctrl-C stops this',
    width = 70,
    height = 4,
    close = true,
  })
  local others = unlocking
  unlocking = nil
  unlocked = { at = vim.uv.hrtime(), worked = worked }
  if worked then
    M.load()
  end
  for _, done in ipairs(others) do
    done(worked)
  end
  return worked
end

--- Whether `ssh` has to ask the user something before a connection works: whether a server is the
--- right one, or for a password, a passphrase or a code.
local function wants_login(err)
  local data = type(err.data) == 'table' and err.data or {}
  return data.kind == 'tunnel'
    and type(data.hint) == 'string'
    and data.hint:find('querent connection login', 1, true) ~= nil
end

local signing_in = {}
--- When the last question about a server was answered, and how. What was asked for before that has
--- its answer already.
local signed_in = {}

--- After an error on the way through an SSH server: offers to sign in there, in a terminal window.
--- Returns whether that worked, so whatever has failed can be tried again. Several that need the
--- same connection share one question. `since` is when the request that has failed was sent.
function M.sign_in(name, err, since)
  if not name or not wants_login(err) then
    return false
  end
  local last = signed_in[name]
  if last and since and since < last.at then
    return last.worked
  elseif signing_in[name] then
    return async.wait(function(done)
      table.insert(signing_in[name], done)
    end)
  end
  signing_in[name] = {}
  local agreed = async.wait(function(done)
    float.ask({
      title = 'SSH server of ' .. name,
      lines = vim.list_extend(
        util.wrap(err.message .. '.', 70),
        { '', 'A terminal window can let `ssh` ask you what it needs.' }
      ),
      choices = { { key = 's', text = 'Sign in at the SSH server', value = true } },
      no = 'Not now',
    }, done)
  end)
  local worked = agreed ~= nil
    and terminal.querent({ 'connection', 'login', name }, {
      title = 'Sign in at the SSH server of ' .. name,
      close = true,
    })
  local others = signing_in[name]
  signing_in[name] = nil
  signed_in[name] = { at = vim.uv.hrtime(), worked = worked }
  for _, done in ipairs(others) do
    done(worked)
  end
  return worked
end

--- Lets the user choose a connection. Returns its name. Opens at once with the list that is known,
--- because whoever types on would otherwise type into their file.
function M.pick(title, current)
  local add = { text = 'add a connection', parts = { { '+ Add a connection', 'QuerentDim' } } }
  local function items()
    local list, widest = {}, 0
    if not M.list then
      return list
    end
    for _, connection in ipairs(M.list) do
      widest = math.max(widest, #connection.name)
    end
    for _, connection in ipairs(M.list) do
      local parts = {
        { connection.name == current and '● ' or '  ', 'QuerentKey' },
        { connection.name .. (' '):rep(widest + 2 - #connection.name) },
      }
      vim.list_extend(parts, M.marks(connection))
      table.insert(list, { text = connection.name, parts = parts, connection = connection })
    end
    table.insert(list, add)
    return list
  end
  local item = async.wait(function(done)
    local update = picker.pick({
      title = title,
      items = items(),
      selected = current,
      loading = not M.list and 'loading ...' or nil,
    }, done)
    async.go(function()
      local list, problem = M.load()
      if problem then
        util.warn(problem)
      end
      update(list and items() or nil)
    end)
  end)
  if item and item.text == add.text then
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
  -- The session of the old name ends, wherever it is.
  local buffers = require('querent.buffers')
  local plans = {}
  for _, session in ipairs(vim.list_extend({}, sessions.all)) do
    if session.connection == old and sessions.has_changes(session) then
      local plan = buffers.decide(session, 'Rename ' .. old)
      if not plan then
        return
      end
      table.insert(plans, plan)
    end
  end
  for _, plan in ipairs(plans) do
    if not buffers.carry(plan) then
      return
    end
  end
  if not buffers.may_discard_all(plans) then
    return
  end
  if terminal.querent({ 'connection', 'rename', old, new }, { title = 'Rename ' .. old, close = true }) then
    buffers.discard_all(plans)
    require('querent.memory').rename(old, new)
    local moved = require('querent.consoles').rename(old, new)
    require('querent.reopen').rename(old, new, moved)
    require('querent.history').rename(old, new)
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
  terminal.querent({ 'connection', 'test', name }, {
    title = 'Test ' .. name,
    footer = ('Connecting to %s ... Ctrl-C stops this'):format(name),
  })
  M.load()
end

return M
