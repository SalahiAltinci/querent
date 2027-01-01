--- What runs statements: a buffer with SQL, or the list of connections, which reads first rows.
--- Each has a session of its own in the engine, so `begin`, temporary tables and `set` last.
---
--- A session belongs to one connection for good. A buffer that gets another connection gets
--- another session, so whatever still waits for something can't end up in the wrong database.
---
--- Everything that runs is an order. It begins with the key that somebody presses, and holds the
--- session and the text of that moment. Only one at a time exists in a session. `M.stopped` tells
--- whether it may still go on, and has to be asked after each wait.
local async = require('querent.async')
local client = require('querent.client')
local config = require('querent.config')
local events = require('querent.events')
local util = require('querent.util')

local M = {}

local confirm = client.take_confirm()

--- All that exist. Each has
---
--- - `connection`: the name, which never changes
--- - `label`: what the user calls it, such as the name of the file
--- - `id` and `version`: of the session in the engine, once it is open, and of the connection file
---   that it was opened with
--- - `transaction`: `idle`, `open` or `failed`
--- - `mixed`: something ran in this transaction that could commit or undo a part of it, so an end
---   doesn't say what became of all changes: a second `begin` in MySQL, `rollback to a`, `call p()`
--- - `lost`: a transaction ended without the user, who doesn't know yet what that means: `undone`,
---   or `unsure` when nobody knows
--- - `is_special`: something ran here that can have changed the settings of the session, or made
---   something that only it has
--- - `ended`: how the last transaction ended, one of the keys of `ENDED` in `results.lua`, or
---   nothing when only that it has ended is certain
--- - `order`: what runs or is about to
--- - `closed`: nothing may run here any more, and `successor` has its tabs
--- - `tabs` and `current`: results, see `results.lua`
M.all = {}

--- Values longer than this are cut in tables. The engine keeps all of them up to `MAX_CELL`.
local SHOW_CELL = 300
local MAX_CELL = 1000000
--- Of a plan, whose lines are no rows. `max_rows` is about those.
local MAX_PLAN = 100000

local CANCELLED = { code = 'stopped', message = 'cancelled', data = { kind = 'cancelled' } }

function M.new(connection, label)
  local session = { connection = connection, label = label, transaction = 'idle', tabs = {} }
  table.insert(M.all, session)
  return session
end

local function set_transaction(session, state)
  if state and state ~= session.transaction then
    if session.transaction == 'idle' then
      session.ended, session.lost, session.mixed = nil, nil, nil
    end
    session.transaction = state
    events.emit('sessions')
  end
end

--- Forgets the session in the engine. The next statement opens another one and says `why`, because
--- everything that was set in the old one is gone. `keeps_rows` when only the connection to the
--- database has ended: the engine still has the results.
local function forget(session, why, keeps_rows)
  if session.id then
    session.renewed = why or 'connected again, in a new session'
  end
  session.id, session.version, session.is_special = nil, nil, nil
  -- Rows that aren't here yet can't be read any more.
  for _, tab in ipairs(keeps_rows and {} or session.tabs) do
    tab.gone = true
  end
  set_transaction(session, 'idle')
end

--- Ends a session in the engine that has no name here any more. Nobody waits for that.
local function end_in_engine(id)
  if client.is_running() then
    client.send('querent/close', { session = id }, {}, function() end)
  end
end

--- For rows that are `gone`, whatever the reason: the engine has ended, or this session, or there was no
--- room for them any more.
M.NOT_THERE = 'the engine doesn\'t have these rows any more. Run the statement again'

--- What a lost transaction means. `unsure` when something could have committed it: whoever believes
--- that it is undone would do everything twice.
M.LOST = {
  undone = 'the transaction was lost, its changes are undone',
  unsure = 'the transaction was lost. Look whether its changes are kept',
}

--- An open or failed transaction has ended without a `commit` or `rollback` that was answered. `may_commit`
--- says that something was on its way that could commit.
local function lose(session)
  session.lost = (session.may_commit or session.mixed) and 'unsure' or 'undone'
  session.ended = session.lost == 'unsure' and 'unsure' or 'lost'
  session.may_commit = nil
end

--- Whether the database has something to say that casts doubt on a success.
function M.warns(answer)
  return vim.iter(answer.notices or {}):any(function(notice)
    return notice.severity == 'WARNING' or notice.severity == 'ERROR'
  end)
end

--- Notes what became of a transaction that was `before` and isn't there any more. `answer` is
--- nothing after an error, which is then `err`.
local function settle(session, statement, before, answer, err)
  local how = statement.how or statement.step
  local ends = how == 'commit' or how == 'rollback'
  -- The database has said no, for example because of a deferred key, and has rolled back.
  local is_refused = ends and not answer and type(err.data) == 'table' and err.data.kind == 'statement'
  if not ends and (not answer or not statement.mayCommit) then
    -- The database has ended it with an error, or while the statement ran.
    lose(session)
  elseif not ends then
    session.ended = nil
  elseif is_refused and not session.mixed or before == 'failed' and (answer or is_refused) then
    -- Whatever was asked for, there was nothing to keep.
    session.ended = 'rollback'
  elseif not answer then
    session.ended = nil
  elseif session.mixed or M.warns(answer) then
    session.ended = how == 'commit' and 'committed' or 'rolled_back'
  else
    session.ended = how
  end
end

table.insert(client.when_gone, function()
  local lost, unsure = 0, false
  for _, session in ipairs(M.all) do
    if session.transaction ~= 'idle' then
      lose(session)
      unsure = unsure or session.lost == 'unsure'
      lost = lost + 1
    end
    forget(session)
  end
  if lost > 0 then
    -- Short, because Neovim waits for Enter after a longer one. The files say the rest.
    util.warn(
      unsure and 'the engine has ended. Look whether the last changes are kept'
        or lost == 1 and 'the engine has ended. The open transaction is undone'
        or ('the engine has ended. %d open transactions are undone'):format(lost)
    )
  end
  events.emit('sessions')
end)

--- Begins an order, or returns nothing when the one before isn't over.
function M.begin(session)
  if session.order or session.closed then
    return nil
  end
  local order = { session = session, connection = session.connection }
  session.order = order
  return order
end

function M.finish(order)
  if order.session.order == order then
    order.session.order = nil
  end
  order.running = nil
  events.emit('sessions')
end

--- Why an order may not go on, in words, or nothing.
function M.stopped(order)
  if order.session.closed then
    return ('%s has another connection now'):format(order.session.label)
  elseif order.cancelled then
    return 'cancelled'
  end
end

local open

--- Makes sure that there is a session in the engine for this order. Returns whether, or an error.
function open(order)
  local session = order.session
  if session.id then
    if not order.version or session.version == order.version then
      return true
    end
    -- Somebody has edited the connection. `run.lua` has seen to an open transaction.
    end_in_engine(session.id)
    forget(session, 'the connection was changed, so in a new session')
  end
  local since = vim.uv.hrtime()
  local answer, err = async.wait(function(done)
    -- Connecting can take a while. Whoever cancels doesn't wait for it, and a session that comes
    -- after that belongs to nobody.
    local over = false
    order.give_up = function()
      over = true
      done(nil, CANCELLED)
    end
    client.send('querent/open', { connection = order.connection }, {}, function(answer, err)
      if not over then
        done(answer, err)
      elseif answer then
        end_in_engine(answer.session)
      end
    end)
  end)
  order.give_up = nil
  if not answer and not M.stopped(order) and require('querent.connections').sign_in(order.connection, err, since) then
    return open(order)
  elseif not answer then
    return false, err
  elseif M.stopped(order) then
    end_in_engine(answer.session)
    return false, CANCELLED
  end
  session.id, session.version = answer.session, answer.version
  return true
end

--- Whether another session would do the same afterwards. A statement that nobody knows can set
--- anything, and `create table` can make a temporary one.
local function is_special(statement)
  if statement.how then
    return false
  end
  local is_plain = vim.list_contains({ 'read', 'write', 'transaction' }, statement.class)
  return not is_plain or statement.text:lower():find('set_config', 1, true) ~= nil
end

--- Whether it only sets or forgets a savepoint. While the transaction goes on after that, nothing of
--- it was committed or undone.
local function is_savepoint(statement)
  local first = statement.text and statement.text:lower():match('^%a+')
  return first == 'savepoint' or first == 'release'
end

--- Runs one statement of an order and waits for its answer. `confirmed` means that the user has
--- just agreed to this very statement. With `statement.how` instead of a text, ends the transaction
--- with whatever the database has for that. With `arranged`, the engine runs the statement of the
--- result in the tab `instead` once more, with a condition and an order around it.
---
--- Not for others to call: `run.lua` asks the user. No function that a program outside of this
--- Neovim could call by its name takes the agreement as a parameter.
local function execute(order, statement, options)
  local session = order.session
  local before = session.transaction
  local sent = false
  local function once()
    order.request = nil
    local is_open, problem = open(order)
    if not is_open then
      return nil, problem
    end
    order.running.started = vim.uv.hrtime()
    local params = {
      session = session.id,
      connection = order.connection,
      version = order.version,
      sql = statement.text,
      needsEscapes = statement.needsEscapes,
      plan = statement.plan,
      maxRows = statement.plan and MAX_PLAN or options.max_rows or config.options.max_rows,
      maxCell = MAX_CELL,
      showCell = SHOW_CELL,
    }
    local method = 'querent/run'
    if options.arranged then
      local its = options.arranged.order
      method, params.sql, params.needsEscapes = 'querent/arrange', nil, nil
      params.result, params.filter = options.instead.id, options.arranged.filter
      params.order = its and { column = its.column - 1, descending = its.descending }
    elseif options.confirmed then
      confirm('querent/run', params)
    end
    local result, err = async.wait(function(done)
      if M.stopped(order) then
        done(nil, CANCELLED)
      elseif options.arranged and options.instead.gone then
        -- Another engine has begun, where this number can be that of another result.
        done(nil, { code = client.OUTDATED, message = M.NOT_THERE })
      elseif statement.how then
        order.request =
          client.send('querent/endTransaction', { session = session.id, how = statement.how }, {}, done)
      else
        order.request = client.send(method, params, {}, done)
      end
    end)
    sent = order.request ~= nil
    if sent and is_special(statement) then
      session.is_special = true
    end
    return result, err
  end
  order.running = { started = vim.uv.hrtime(), sql = statement.text or statement.how, class = statement.class }
  -- Stays until the database has answered.
  session.may_commit = before == 'open' and (statement.how == 'commit' or statement.mayCommit)
  events.emit('sessions')
  local answer, err = once()
  local is_gone = err and err.code == client.GONE and sent
  local is_lost = err
    and (
      is_gone
      or err.code == client.NOT_FOUND and session.id
      or err.code == client.DATABASE and err.data.kind == 'lost'
    )
  if is_lost and not session.closed then
    if before ~= 'idle' and not session.lost then
      -- First, because the results say what became of it as soon as it is over.
      lose(session)
    end
    forget(session, nil, not is_gone)
    -- A server or a firewall closes a connection that nobody has used for a while. Whatever
    -- certainly only reads can run again, if there is nothing that the old session knew.
    if before == 'idle' and statement.class == 'read' and not order.cancelled and not is_gone then
      answer, err = once()
    elseif before == 'idle' and statement.class ~= 'read' and statement.step ~= 'begin' then
      err.is_unknown = true
      err.advice = 'Nobody knows whether it took effect. Look before you run it again.'
    elseif before ~= 'idle' and session.lost == 'unsure' then
      err.is_unknown = true
      err.advice = 'Nobody knows whether the changes of the transaction are kept. Look before you run it again.'
    elseif before ~= 'idle' then
      err.advice = 'The open transaction is lost with it: the database undoes its changes.'
    end
  end
  order.running, order.request = nil, nil
  if not session.closed then
    if session.id then
      (answer or err).renewed, session.renewed = session.renewed, nil
    end
    local state = answer and answer.transaction or type(err.data) == 'table' and err.data.transaction or nil
    if state and not is_lost then
      if state == 'idle' and before ~= 'idle' then
        settle(session, statement, before, answer, err)
        if err then
          err.advice = session.lost and util.sentence(M.LOST[session.lost]) or 'The transaction has ended with this error.'
        end
      elseif state ~= 'idle' and before ~= 'idle' and statement.mayCommit and not is_savepoint(statement) then
        session.mixed = true
      end
    end
    if state then
      session.may_commit = nil
      set_transaction(session, state)
    end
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

--- Saves changes of rows, to which the user has just agreed, and waits for the answer. The engine
--- runs exactly these statements, all or none. `request` has the `result`, the `changes` and the
--- `statements`.
---
--- Returns the answer of the engine, or nothing and an error. With `err.is_unknown`, nobody knows
--- whether the changes are saved. Without it, they certainly aren't. Then `is_renewed` tells that the
--- connection had ended, and that only the user can say whether the same may run in a new session: in
--- the old one, something was set that could give the changes another meaning.
---
--- Not for others to call, as `execute`: `edit.lua` asks the user.
local function save(order, request)
  local session = order.session
  local before = session.transaction
  local sent = false
  local function once()
    order.request = nil
    local is_open, problem = open(order)
    if not is_open then
      return nil, problem
    end
    order.running.started = vim.uv.hrtime()
    local params = vim.tbl_extend('error', request, {
      session = session.id,
      connection = order.connection,
      version = order.version,
    })
    confirm('querent/save', params)
    local result, err = async.wait(function(done)
      if M.stopped(order) then
        done(nil, CANCELLED)
      else
        order.request = client.send('querent/save', params, {}, done)
      end
    end)
    sent = order.request ~= nil
    return result, err
  end
  order.running = { started = vim.uv.hrtime(), sql = table.concat(request.statements, '; '), class = 'write' }
  -- These statements never end a transaction of the user.
  session.may_commit = nil
  events.emit('sessions')
  local answer, err = once()
  local is_renewed = false
  local function is_lost()
    return answer and answer.lost or err and err.code == client.NOT_FOUND and session.id ~= nil and sent
  end
  if is_lost() and not session.closed and before == 'idle' and not order.cancelled then
    -- A server or a firewall has closed a connection that nobody has used for a while. Nothing was
    -- saved in it, so the same can run again.
    local is_certain = not answer or answer.outcome == 'notSaved' and #(answer.problems or {}) == 0
    local was_special = session.is_special
    if is_certain then
      forget(session, nil, true)
    end
    if is_certain and was_special then
      is_renewed = true
    elseif is_certain then
      answer, err = once()
    end
  end
  order.running, order.request = nil, nil
  if is_renewed then
    events.emit('sessions')
    return nil, err or { message = answer.error and answer.error.message or 'the connection has ended' }, true
  end
  if err and err.code == client.GONE and sent then
    if before == 'idle' then
      err.is_unknown = true
    end
    if before ~= 'idle' and not session.lost and not session.closed then
      lose(session)
    end
  elseif is_lost() and not session.closed then
    if before ~= 'idle' and not session.lost then
      lose(session)
    end
    forget(session, nil, true)
  elseif answer and not session.closed then
    if before ~= 'idle' and answer.transaction == 'idle' then
      -- An error has ended the transaction as a whole.
      lose(session)
    end
    set_transaction(session, answer.transaction)
  end
  events.emit('sessions')
  return answer, err
end

--- As `take_execute`, for `edit.lua`.
function M.take_save()
  local taken = save
  save = nil
  return taken
end

--- Cancels what runs or is about to. Returns whether there was something.
function M.cancel(session)
  local order = session.order
  if not order then
    return false
  end
  order.cancelled = true
  if order.request then
    client.cancel(order.request)
  elseif order.give_up then
    order.give_up()
  end
  events.emit('sessions')
  return true
end

--- Closes the session for good, which rolls back what is open. Never waits.
local function close(session)
  session.closed = true
  M.cancel(session)
  if session.id then
    end_in_engine(session.id)
  end
  forget(session)
  for index, other in ipairs(M.all) do
    if other == session then
      table.remove(M.all, index)
      break
    end
  end
end

--- Closes a session that nobody needs any more.
function M.drop(session)
  close(session)
  events.emit('sessions')
end

--- Closes a session and returns a new one for another connection, which gets the results.
function M.replace(old, connection)
  close(old)
  local session = M.new(connection, old.label)
  session.tabs, session.current = old.tabs, old.current
  old.tabs, old.current, old.successor = {}, nil, session
  for _, tab in ipairs(session.tabs) do
    tab.session = session
  end
  events.emit('sessions')
  return session
end

--- Where the results of a session belong now.
function M.home(session)
  while session.successor do
    session = session.successor
  end
  return session
end

--- Whether an order that may change something isn't over.
function M.is_writing(session)
  return session.order ~= nil and session.order.may_write == true
end

--- The results of a session with changes that aren't saved.
function M.unsaved(session)
  return vim.tbl_filter(function(tab)
    return tab.unsaved > 0
  end, session.tabs)
end

--- Whether leaving now would undo something, or lose changes that the user has typed.
function M.has_changes(session)
  return session.transaction == 'open' or M.is_writing(session) or #M.unsaved(session) > 0
end

--- Waits until nothing runs any more.
function M.wait(session)
  while session.order do
    async.sleep(30)
  end
end

return M
