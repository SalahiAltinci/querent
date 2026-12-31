--- `:Querent` and its subcommands.
local async = require('querent.async')
local util = require('querent.util')

local M = {}

local function buffers()
  return require('querent.buffers')
end

local function connections()
  return require('querent.connections')
end

--- Does something with a connection: the named one, or one that the user picks.
local function with_connection(title, work)
  return function(name)
    async.go(function()
      name = name or connections().pick(title)
      if name then
        work(name)
      end
    end)
  end
end

local function names()
  local all = connections()
  if not all.list then
    async.go(all.load)
    -- Usually it is here before the user has typed the next letter.
    vim.wait(300, function()
      return all.list ~= nil
    end, 10)
  end
  return vim.tbl_map(function(connection)
    return connection.name
  end, all.list or {})
end

local FORMATS = { 'csv', 'json', 'insert' }

--- Each has what it `run`s, what it does as a `text`, and `complete` for what may follow.
M.commands = {
  sidebar = {
    text = 'Show or hide the list of connections. The same as without a subcommand',
    run = function()
      require('querent.sidebar').toggle()
    end,
  },
  connect = {
    text = 'Use another connection for this file',
    complete = names,
    run = function(name)
      buffers().connect(vim.api.nvim_get_current_buf(), name)
    end,
  },
  disconnect = {
    text = 'Use no connection for this file any more',
    run = function()
      buffers().disconnect(vim.api.nvim_get_current_buf())
    end,
  },
  console = {
    text = 'Write SQL for a connection, in a file that is kept',
    complete = names,
    run = with_connection('Open the console of', function(name)
      require('querent.consoles').open(name)
    end),
  },
  run = {
    text = 'Run the statement under the cursor, or with a range the statements in these lines',
    run = function(_, _, options)
      local buffer = vim.api.nvim_get_current_buf()
      if options.range > 0 then
        buffers().run_lines(buffer, options.line1, options.line2)
      else
        buffers().run_statement(buffer)
      end
    end,
  },
  file = {
    text = 'Run the whole file, one statement after the other, up to the first error',
    run = function()
      buffers().run_file(vim.api.nvim_get_current_buf())
    end,
  },
  cancel = {
    text = 'Cancel what is running',
    run = function()
      buffers().cancel()
    end,
  },
  commit = {
    text = 'Keep the changes of the open transaction',
    run = function()
      buffers().end_transaction('commit')
    end,
  },
  rollback = {
    text = 'Undo the changes of the open transaction',
    run = function()
      buffers().end_transaction('rollback')
    end,
  },
  results = {
    text = 'Show the results again',
    run = function()
      local session = buffers().current_session()
      if session then
        require('querent.results').open(session, vim.api.nvim_get_current_buf())
      else
        util.say('nothing has run here yet')
      end
    end,
  },
  copy = {
    text = 'Copy all rows of the result as csv, json or insert, or only the row or cell',
    complete = function()
      return vim.list_extend({ 'cell', 'row' }, FORMATS)
    end,
    run = function(what)
      local results = require('querent.results')
      if what == 'cell' then
        results.copy_cell()
      elseif what == 'row' then
        results.copy_row()
      elseif what == nil or vim.list_contains(FORMATS, what) then
        results.copy(what)
      else
        util.warn(('`%s` can\'t be copied. Use cell, row, csv, json or insert'):format(what))
      end
    end,
  },
  more = {
    text = 'Get more rows of the result, when there are more',
    run = function()
      require('querent.results').more()
    end,
  },
  messages = {
    text = 'Show what the database has said about the statement',
    run = function()
      require('querent.results').messages()
    end,
  },
  keep = {
    text = 'Keep this result, so that new ones don\'t replace it',
    run = function()
      require('querent.results').keep()
    end,
  },
  next = {
    text = 'Go to the next tab',
    run = function()
      M.step(1)
    end,
  },
  previous = {
    text = 'Go to the previous tab',
    run = function()
      M.step(-1)
    end,
  },
  tabs = {
    text = 'Pick a tab from a list',
    run = function()
      if require('querent.results').tab_of(vim.api.nvim_get_current_buf()) then
        require('querent.results').pick(0)
      else
        buffers().pick(0)
      end
    end,
  },
  close = {
    text = 'Close this tab',
    run = function()
      local buffer = vim.api.nvim_get_current_buf()
      if require('querent.results').tab_of(buffer) then
        require('querent.results').close()
      elseif buffers().state[buffer] then
        buffers().close(buffer)
      else
        util.say('this window has no tabs of Querent')
      end
    end,
  },
  find = {
    text = 'Find a table, view or function by its name',
    complete = names,
    run = function(name)
      local state = buffers().state[vim.api.nvim_get_current_buf()]
      require('querent.sidebar').find(name or state and state.session.connection)
    end,
  },
  refresh = {
    text = 'Ask the database again for its tables',
    run = function()
      require('querent.sidebar').refresh()
    end,
  },
  add = {
    text = 'Add a connection',
    run = function(name)
      async.go(connections().add, name)
    end,
  },
  edit = {
    text = 'Change a connection',
    complete = names,
    run = with_connection('Change', function(name)
      connections().edit(name)
    end),
  },
  rename = {
    text = 'Give a connection another name',
    complete = names,
    run = function(old, new)
      async.go(function()
        old = old or connections().pick('Rename')
        if old then
          connections().rename(old, new)
        end
      end)
    end,
  },
  test = {
    text = 'Test a connection',
    complete = names,
    run = with_connection('Test', function(name)
      connections().test(name)
    end),
  },
  remove = {
    text = 'Delete a connection',
    complete = names,
    run = with_connection('Delete', function(name)
      connections().remove(name)
    end),
  },
  unlock = {
    text = 'Open the SSH key',
    run = function()
      async.go(connections().unlock)
    end,
  },
  build = {
    text = 'Build the program in the folder of the plugin. Needs Rust',
    run = function()
      require('querent.install').build()
    end,
  },
  install = {
    text = 'Download the finished program for this version of the plugin',
    complete = function()
      return { 'cancel' }
    end,
    run = function(what)
      require('querent.install').run(what)
    end,
  },
  stop = {
    text = 'End the engine, with all its sessions',
    run = function()
      require('querent.stop').run()
    end,
  },
  keys = {
    text = 'Show the keys of this window',
    run = function()
      local place = util.role(0) or 'sql'
      require('querent.keys').help(place)
    end,
  },
}

--- Goes to another tab, of the results if the cursor is there.
function M.step(by)
  if require('querent.results').tab_of(vim.api.nvim_get_current_buf()) then
    require('querent.results').step(by)
  else
    buffers().step(by)
  end
end

function M.run(options)
  local words = options.fargs
  local name = words[1] or 'sidebar'
  local command = M.commands[name]
  if not command then
    util.warn(('there is no `:Querent %s`. Tab completes what there is'):format(name))
    return
  end
  -- Everything that shows the state of a buffer listens from now on.
  require('querent.leave')
  buffers()
  command.run(words[2], words[3], options)
end

function M.complete(typed, line)
  local words = vim.split(line, '%s+', { trimempty = true })
  local before = #words - (typed == '' and 0 or 1)
  local list
  if before <= 1 then
    list = vim.tbl_keys(M.commands)
    table.sort(list)
  elseif before == 2 then
    local command = M.commands[words[2]]
    list = command and command.complete and command.complete() or {}
  end
  return vim.tbl_filter(function(name)
    return vim.startswith(name, typed)
  end, list or {})
end

return M
