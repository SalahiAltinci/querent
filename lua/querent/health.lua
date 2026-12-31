--- `:checkhealth querent`: says what is missing and what to do about it.
local async = require('querent.async')
local client = require('querent.client')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

--- Runs something that waits, for up to ten seconds.
local function wait_for(work)
  local result
  async.go(function()
    result = { work() }
  end)
  vim.wait(10000, function()
    return result ~= nil
  end, 20)
  return unpack(result or { nil, { message = 'no answer within 10 seconds' } })
end

--- What this version of the plugin was made with.
local function own_version()
  for line in io.lines(program.root .. '/Cargo.toml') do
    local version = line:match('^version = "(.-)"')
    if version then
      return version
    end
  end
end

local function check_program()
  vim.health.start('The program')
  local path, problem = program.find()
  if not path then
    vim.health.error(problem)
    return false
  end
  local answer = vim.system({ path, '--version' }, { text = true, timeout = 10000 }):wait()
  local version = (answer.stdout or ''):match('(%d+%.%d+%.%S+)')
  if not version then
    vim.health.error(('`%s --version` does not work: %s'):format(path, answer.stderr or ''))
    return false
  end
  local ok, own = pcall(own_version)
  if ok and own and own ~= version then
    vim.health.warn(
      ('`%s` has version %s and the plugin %s'):format(path, version, own),
      { '`:Querent build` builds the program again', 'then run `querent stop` in a terminal' }
    )
  else
    vim.health.ok(('`%s`, version %s'):format(path, version))
  end
  return true, version
end

local function check_engine(version)
  vim.health.start('The engine')
  local status, err = wait_for(function()
    return client.request('querent/status', vim.empty_dict(), { quiet = true })
  end)
  if not status then
    vim.health.error(err.message)
    return
  end
  if (status.requests or 0) < client.REQUESTS then
    vim.health.error(client.outdated())
  elseif status.version ~= version then
    vim.health.warn(
      ('the engine that runs has version %s, the program %s'):format(status.version, version),
      'run `querent stop` in a terminal. The next command starts the new one'
    )
  else
    vim.health.ok(
      ('runs, version %s, with %s'):format(status.version, util.many(status.clients, 'client'))
    )
  end
  if status.agent then
    vim.health.warn('the engine takes this Neovim for an AI agent and refuses much: ' .. status.agent, {
      'start Neovim in a terminal of your own, not through an agent',
    })
  end
  for _, note in ipairs(status.notes or {}) do
    vim.health.warn(note)
  end
  local answer, problem = wait_for(function()
    return client.request('querent/connections', vim.empty_dict(), { quiet = true })
  end)
  vim.health.start('Connections')
  if not answer then
    vim.health.error(problem.message)
    return
  end
  if answer.locked and #answer.connections > 0 then
    vim.health.warn('the SSH key is locked', '`:Querent unlock` opens it')
  end
  if #answer.connections == 0 then
    vim.health.info('there are none yet. `:Querent add` adds one')
  end
  for _, connection in ipairs(answer.connections) do
    if connection.problem and connection.problem ~= vim.NIL then
      vim.health.error(('%s: %s'):format(connection.name, connection.problem))
    else
      vim.health.ok(connection.name)
    end
  end
end

local function check_keys()
  vim.health.start('Keys')
  local taken = {}
  local list = require('querent.keys')
  for _, action in ipairs(list.places.sql) do
    for _, key in ipairs(list.of('sql', action[1])) do
      local mode = action[1] == 'run_typing' and 'i' or 'n'
      local mapping = vim.fn.maparg(key, mode, false, true)
      if not vim.tbl_isempty(mapping) and not (mapping.desc or ''):find('^Querent: ') then
        table.insert(taken, ('`%s` stays yours, so it does not do this: %s'):format(list.readable(key), action[2]))
      end
    end
  end
  if #taken == 0 then
    vim.health.ok('none of your own mappings is in the way')
  else
    vim.health.info(
      table.concat(taken, '\n') .. '\n`:help querent-keys` tells how to choose other keys'
    )
  end
end

function M.check()
  local found, version = check_program()
  if found then
    check_engine(version)
  end
  check_keys()
end

return M
