--- `:Querent stop`: ends the engine, after saying what ends with it.
local async = require('querent.async')
local install = require('querent.install')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

local function ask(lines)
  return async.wait(function(done)
    require('querent.float').ask({
      title = ' Stop the engine ',
      lines = lines,
      choices = { { key = 'y', text = 'stop it', value = true } },
      no = 'keep it running',
      danger = true,
    }, done)
  end)
end

local function stop()
  local path, problem = program.find()
  if not path then
    util.warn(problem)
    return
  end
  local status = install.command({ path, 'status' }, 10000)
  if status.stderr:find('no engine is running') then
    util.say('no engine is running')
    return
  end
  local sessions = tonumber(status.stdout:match('\nsessions%s+(%d+)'))
  local clients = tonumber(status.stdout:match('\nclients%s+(%d+)'))
  local lines = {
    'The engine ends, and all its sessions with it, also those of other',
    'Neovims, shells and agents. Open transactions are rolled back.',
    '',
  }
  if sessions and clients then
    table.insert(lines, ('Now: %s and %s.'):format(util.many(sessions, 'session'), util.many(clients, 'client')))
  else
    table.insert(lines, 'How many there are now, the engine does not say.')
  end
  if status.stdout:find('\nwindow ') then
    vim.list_extend(lines, {
      '',
      'The window for Touch ID or your password is open. Its answer will not',
      'count any more, and the engine ends only when you have closed it.',
    })
  end
  if not ask(lines) then
    util.say('the engine keeps running')
    return
  end
  -- The engine gives its sessions 10 seconds to roll back.
  local answer = install.command({ path, 'stop' }, 30000)
  if answer.timed_out then
    local has_window = answer.stderr:find('Touch ID', 1, true)
    util.warn(
      'the engine did not end within 30 seconds'
        .. (has_window and '. It waits until you have closed the window for Touch ID or your password' or '')
    )
  elseif answer.code ~= 0 then
    util.warn(vim.trim(answer.stderr):gsub('^querent: ', ''))
  elseif answer.stdout:find('by a signal') then
    util.say('the engine did not answer and was ended by a signal. The next command starts a new one')
  else
    util.say('the engine has stopped. The next command starts a new one')
  end
end

function M.run()
  async.go(stop)
end

return M
