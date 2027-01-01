--- The connection to the engine. All buffers and windows of this Neovim share one, which Neovim's
--- own language server client holds.
local async = require('querent.async')
local problems = require('querent.problems')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

local PROTOCOL = 1
--- The number of the requests that this plugin needs, `REQUESTS` in crates/protocol.
M.REQUESTS = 10

--- Codes of errors, see "Protocol" in docs/design.md.
M.DATABASE = -32001
M.LOCKED = -32002
M.REFUSED = -32003
M.NEEDS_CONFIRMATION = -32004
M.NOT_FOUND = -32005
M.OUTDATED = -32006
--- Not from the engine: there is none, or it has ended.
M.GONE = 'gone'

local client
--- Functions that wait for the client while it starts.
local waiting
--- Requests without an answer. Neovim forgets them when the program ends.
local pending = {}
local told_about_agent = false
--- What the user has just agreed to: this in this session. By the table of parameters.
local agreed = setmetatable({}, { __mode = 'k' })

--- The requests that can change data, and what the user has seen of each.
local WRITES = {
  ['querent/run'] = function(params)
    return params.sql
  end,
  ['querent/save'] = function(params)
    return table.concat(params.statements, '\0') .. (params.anySettings and '\0with any settings' or '')
  end,
}

--- Marks the parameters of a request as something that the user has agreed to. Only for
--- `session.lua`, which takes this once and gives it to `run.lua` and `edit.lua`, which ask.
local function confirm(method, params)
  agreed[params] = {
    method = method,
    session = params.session,
    connection = params.connection,
    version = params.version,
    text = WRITES[method](params),
  }
end

--- Whether somebody has agreed to exactly this. Each agreement is good for one time.
local function take_agreement(method, params)
  local its = agreed[params]
  agreed[params] = nil
  if not its or its.method ~= method or its.text ~= WRITES[method](params) then
    return false
  end
  for _, name in ipairs({ 'session', 'connection', 'version' }) do
    if params[name] ~= its[name] then
      return false
    end
  end
  return true
end

function M.take_confirm()
  local taken = confirm
  confirm = nil
  return taken
end

--- Shows a table of a connection. `buffers.lua` puts it here.
M.on_definition = function() end

--- Called with nothing when the engine is gone, with all its sessions.
M.when_gone = {}
--- Called after each start.
M.when_started = {}

local function gone(message)
  return { code = M.GONE, message = message }
end

local function started(new, problem)
  local callbacks = waiting or {}
  waiting = nil
  client = new
  for _, callback in ipairs(callbacks) do
    callback(new, problem)
  end
end

--- `querent lsp` says on stderr why it can't work, which Neovim puts into a log that nobody
--- reads. So this runs it again, without input, and reads what it says.
local function ask_for_reason(path, done)
  vim.system({ path, 'lsp' }, { stdin = '', text = true, timeout = 35000 }, function(result)
    local text = vim.trim(result.stderr or ''):gsub('^querent: ', '')
    if text == '' then
      text = ('`%s lsp` ended with code %d and said nothing'):format(path, result.code)
    end
    vim.schedule(function()
      done(text)
    end)
  end)
end

local function tell_about_agent()
  if told_about_agent then
    return
  end
  M.send('querent/status', vim.empty_dict(), {}, function(status)
    if status and status.agent and not told_about_agent then
      told_about_agent = true
      util.warn(
        'the engine takes this Neovim for an AI agent, so it only shows what agents may see, and '
          .. 'many things here are refused.\nReason: '
          .. status.agent
      )
    end
  end)
end

local lists = 0

local function text_before_cursor()
  local cursor = vim.api.nvim_win_get_cursor(0)
  return vim.api.nvim_get_current_line():sub(1, cursor[2]), cursor[1], vim.api.nvim_get_current_buf()
end

--- Neovim shows the answer that comes last, also when it is an old one, and an empty one closes a
--- list that is there. So only the answer to the last question gets through, and only while the
--- text still goes on from where it was.
local function only_latest(callback)
  lists = lists + 1
  local mine, before, row, buffer = lists, text_before_cursor()
  return function(...)
    if mine ~= lists then
      return
    end
    local now, row_now, buffer_now = text_before_cursor()
    if
      buffer == buffer_now
      and row == row_now
      and vim.startswith(now, before)
      and now:sub(#before + 1):find('^[%w_]*$')
    then
      callback(...)
    end
  end
end

--- How often an engine that is just ending may be in the way of a new one.
local ATTEMPTS = 10

local function start(attempt)
  attempt = attempt or 1
  local path, problem = program.find()
  if not path then
    started(nil, gone(problem))
    return
  end
  local initialized = false
  local config = {
    name = 'querent',
    init_options = { client = 'editor', protocol = PROTOCOL },
    cmd = function(dispatchers)
      local rpc = vim.lsp.rpc.start({ path, 'lsp' }, dispatchers)
      -- Every request goes through here, whoever sends it: this plugin, or something that has
      -- found the client with `vim.lsp.get_clients`. So nothing returned below leads past it, and
      -- nobody but `run.lua` and `edit.lua` can say that the user has agreed.
      local function request(method, params, callback, ...)
        if WRITES[method] and type(params) == 'table' then
          params = vim.tbl_extend('force', params, { confirmed = take_agreement(method, params) })
        end
        params, callback = require('querent.format').complete(method, params, callback)
        if method == 'textDocument/completion' and type(params) == 'table' and params.context then
          -- For the list. The plugin's own question whether something is chosen has no context.
          callback = only_latest(callback)
        end
        if method == 'textDocument/definition' and type(params) == 'table' then
          -- The engine has no place in a file for it. The table is in the list of connections.
          local place = { uri = params.textDocument.uri, position = params.position }
          return rpc.request('querent/tableAt', place, function(err, found)
            if not err and type(found) == 'table' and found.name then
              vim.schedule(function()
                M.on_definition(vim.b[vim.uri_to_bufnr(place.uri)].querent, found)
              end)
              callback(nil, {
                uri = place.uri,
                range = { start = place.position, ['end'] = place.position },
              })
            else
              if not err and type(found) == 'table' and found.reading then
                vim.schedule(function()
                  util.say('the tables are still being read. Try again in a moment')
                end)
              end
              -- Not `vim.NIL`, which Neovim takes for a place.
              callback(err, nil)
            end
          end, ...)
        end
        if method ~= 'initialize' then
          return rpc.request(method, params, callback, ...)
        end
        -- Neovim only logs why the engine refuses to talk to it.
        return rpc.request(method, params, function(err, result)
          if err then
            initialized = true
            rpc.terminate()
            started(nil, gone(err.message))
          else
            callback(err, result)
          end
        end, ...)
      end
      return {
        request = request,
        notify = function(method, params)
          return not WRITES[method] and rpc.notify(method, params)
        end,
        is_closing = function()
          return rpc.is_closing()
        end,
        terminate = function()
          return rpc.terminate()
        end,
      }
    end,
    on_init = function(new, answer)
      problems.watch(vim.lsp.diagnostic.get_namespace(new.id))
      -- See `textDocument/definition` above.
      new.server_capabilities.definitionProvider = true
      local its = vim.tbl_get(answer or {}, 'experimental', 'querent', 'requests') or 0
      vim.schedule(function()
        initialized = true
        if its < M.REQUESTS then
          new:stop(true)
          started(nil, gone(M.outdated()))
          return
        end
        started(new)
        tell_about_agent()
        for _, callback in ipairs(M.when_started) do
          callback()
        end
      end)
    end,
    on_exit = function(code, _, id)
      vim.schedule(function()
        if not initialized and code == 0 and attempt < ATTEMPTS then
          -- It has reached an engine that was ending at that moment.
          vim.defer_fn(function()
            start(attempt + 1)
          end, 100 * attempt)
          return
        elseif not initialized and code == 0 then
          started(nil, gone('the engine from before is still ending. Try again in a moment'))
          return
        elseif not initialized then
          ask_for_reason(path, function(reason)
            started(nil, gone(reason))
          end)
          return
        end
        if not client or client.id ~= id then
          return
        end
        client = nil
        -- First, so that whoever waits finds the sessions as they are now.
        for _, callback in ipairs(M.when_gone) do
          callback()
        end
        -- Each takes itself out of the table, and does nothing when it isn't there any more.
        for _, done in ipairs(vim.tbl_keys(pending)) do
          done(nil, gone('the engine has ended. The next command starts it again'))
        end
      end)
    end,
  }
  local id = vim.lsp.start(config, {
    attach = false,
    reuse_client = function()
      return false
    end,
  })
  if not id then
    started(nil, gone(('`%s` does not start'):format(path)))
  end
end

function M.is_running()
  return client ~= nil and not client:is_stopped()
end

--- The client, or nothing and an error. Has to be called with `async.go`.
function M.get()
  if M.is_running() then
    return client
  end
  return async.wait(function(done)
    if waiting then
      table.insert(waiting, done)
    else
      waiting = { done }
      start()
    end
  end)
end

--- Sends a request to a client that runs, and calls `done` with the result or the error.
--- Returns the number of the request.
function M.send(method, params, options, done)
  if not M.is_running() then
    done(nil, gone('the engine has ended. The next command starts it again'))
    return
  end
  local function finish(result, err)
    if pending[finish] then
      pending[finish] = nil
      done(result, err)
    end
  end
  pending[finish] = true
  local sent, id = client:request(method, params, function(err, result)
    if err and err.code == -32601 then
      err = { code = err.code, message = M.outdated() }
    end
    if type(result) == 'table' and not vim.islist(result) then
      util.without_null(result)
    elseif result == vim.NIL then
      result = nil
    end
    finish(not err and (result or {}) or nil, err)
  end, options.buffer or 0)
  if not sent then
    finish(nil, gone('the engine has ended. The next command starts it again'))
  end
  return id
end

function M.outdated()
  return 'the program or the engine that runs is older than the plugin. `:Querent install` or '
    .. '`:Querent build` gets the new program, then `:Querent stop` ends the old engine'
end

--- Sends a request and waits. Starts the engine, and when the SSH key is locked, lets the user
--- open it and tries again.
---
--- - `buffer`: its latest changes are sent first
--- - `quiet`: nobody has asked for this just now, so don't ask for a passphrase
--- - `on_start`: gets the number of the request, for `M.cancel`
---
--- Returns the result, or nothing and an error with `code`, `message` and `data`.
function M.request(method, params, options)
  options = options or {}
  while true do
    local running, problem = M.get()
    if not running then
      return nil, problem
    end
    local since = vim.uv.hrtime()
    local result, err = async.wait(function(done)
      local id = M.send(method, params, options, done)
      if options.on_start and id then
        options.on_start(id)
      end
    end)
    if not err or options.quiet then
      return result, err
    end
    local connections = require('querent.connections')
    local name = type(params) == 'table' and params.connection or nil
    if err.code == M.LOCKED then
      if not connections.unlock(name, since) then
        return nil, { code = M.LOCKED, message = 'the SSH key is still locked' }
      end
    elseif not connections.sign_in(name, err, since) then
      return nil, err
    end
  end
end

--- The answer to the request says what became of it.
function M.cancel(id)
  if M.is_running() then
    client:cancel_request(id)
  end
end

--- What went wrong, in words, without the position in the statement.
function M.describe(err)
  local data = type(err.data) == 'table' and err.data or {}
  local lines = { err.message }
  if err.code == M.NOT_FOUND and err.message:find('^there is no connection named') then
    local key = require('querent.keys').first('sql', 'connection')
    lines[1] = err.message .. (key and ('. `%s` chooses another'):format(key) or '')
  end
  for _, part in ipairs({ { 'Detail', data.detail }, { 'Hint', data.hint } }) do
    if part[2] and part[2] ~= vim.NIL then
      table.insert(lines, part[1] .. ': ' .. part[2])
    end
  end
  return table.concat(lines, '\n')
end

return M
