--- What runs statements: a buffer with SQL, or the list of connections, which reads first rows.
--- Each has a session of its own in the engine, so `begin`, temporary tables and `set` last.
local async = require('querent.async')
local client = require('querent.client')
local config = require('querent.config')
local events = require('querent.events')

local M = {}

--- All that exist. Each has
---
--- - `connection`: the name
--- - `label`: what the user calls it, such as the name of the file
--- - `id`: of the session in the engine, once it is open
--- - `transaction`: `idle`, `open` or `failed`
--- - `running`: `started`, `sql` and `class` of the statement, while there is one
--- - `tabs` and `current`: results, see `results.lua`
M.all = {}

--- Values longer than this are cut in tables. The engine keeps all of them up to `MAX_CELL`.
local SHOW_CELL = 300
local MAX_CELL = 1000000

function M.new(connection, label)
  local session = { connection = connection, label = label, transaction = 'idle', tabs = {} }
  table.insert(M.all, session)
  return session
end

local function set_transaction(session, state)
  if state and state ~= session.transaction then
    session.transaction = state
    events.emit('sessions')
  end
end

--- Forgets the session in the engine. The next statement opens another one.
local function forget(session)
  session.id = nil
  session.opening = nil
  -- Rows that aren't here yet can't be read any more.
  for _, tab in ipairs(session.tabs) do
    tab.gone = true
  end
  set_transaction(session, 'idle')
end

table.insert(client.when_gone, function()
  for _, session in ipairs(M.all) do
    forget(session)
  end
  events.emit('sessions')
end)

local function open(session)
  if session.id then
    return session.id
  end
  local answer, err = client.request('querent/open', { connection = session.connection })
  if not answer then
    return nil, err
  end
  session.id = answer.session
  return session.id
end

--- Runs one statement and waits for its answer. `confirmed` means that the user has just agreed
--- to this very statement.
---
--- Not for others to call: `run.lua` asks the user. No function that a program outside of this
--- Neovim could call by its name takes the agreement as a parameter.
local function execute(session, statement, options)
  local before = session.transaction
  local function once()
    local id, problem = open(session)
    if not id then
      return nil, problem
    end
    session.running.started = vim.uv.hrtime()
    return client.request('querent/run', {
      session = id,
      sql = statement.text,
      maxRows = options.max_rows or config.options.max_rows,
      maxCell = MAX_CELL,
      showCell = SHOW_CELL,
      confirmed = options.confirmed or false,
    }, {
      on_start = function(request)
        session.running.request = request
      end,
    })
  end
  session.running = { started = vim.uv.hrtime(), sql = statement.text, class = statement.class }
  events.emit('sessions')
  local answer, err = once()
  local is_lost = err
    and (
      err.code == client.NOT_FOUND and session.id
      or err.code == client.DATABASE and err.data.kind == 'lost'
    )
  if is_lost then
    forget(session)
    -- A server or a firewall closes a connection that nobody has used for a while. Whatever
    -- certainly only reads can run again, if there is nothing that the old session knew.
    if before == 'idle' and statement.class == 'read' and not session.running.cancelled then
      answer, err = once()
      if answer then
        answer.reconnected = true
      end
    elseif before ~= 'idle' then
      err.message = err.message .. '\nThe open transaction is lost with it: the database undoes its changes.'
    end
  end
  session.running = nil
  if answer then
    set_transaction(session, answer.transaction)
  elseif type(err.data) == 'table' then
    set_transaction(session, err.data.transaction)
  end
  events.emit('sessions')
  return answer, err
end

--- Gives the way to run something to `run.lua` alone, once.
function M.take_execute()
  local taken = execute
  execute = nil
  return taken
end

--- Cancels what runs. Returns whether there was something.
function M.cancel(session)
  local running = session.running
  if not running then
    return false
  end
  running.cancelled = true
  if running.request then
    client.cancel(running.request)
  end
  events.emit('sessions')
  return true
end

--- Closes the session in the engine, which rolls back what is open. Never waits.
function M.close(session)
  M.cancel(session)
  if session.id and client.is_running() then
    client.send('querent/close', { session = session.id }, {}, function() end)
  end
  forget(session)
  events.emit('sessions')
end

--- The same for one that nobody needs any more.
function M.drop(session)
  M.close(session)
  for index, other in ipairs(M.all) do
    if other == session then
      table.remove(M.all, index)
      break
    end
  end
end

--- Whether leaving now would undo something.
function M.has_changes(session)
  local running = session.running
  return session.transaction == 'open' or (running ~= nil and running.class ~= 'read')
end

--- Waits until nothing runs any more.
function M.wait(session)
  while session.running do
    async.sleep(30)
  end
end

return M
