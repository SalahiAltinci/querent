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

--- Each has what it `run`s, what it does as a `text`, and `complete` for what may follow. That is
--- one word, or as many as `words` says, and `complete` gets those that are there already.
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
    text = 'Write SQL for a connection, in a file that is kept. A second word opens another one',
    words = 2,
    complete = function(earlier)
      return #earlier == 0 and names() or require('querent.consoles').others(earlier[1])
    end,
    run = function(name, which)
      with_connection('Open the console of', function(chosen)
        require('querent.consoles').open(chosen, which)
      end)(name)
    end,
  },
  history = {
    text = 'Show what has run before, on all connections or one. `off`, `on` and `clear` are for one, or all',
    words = 2,
    complete = function(earlier)
      if #earlier > 0 then
        return vim.list_contains({ 'clear', 'off', 'on' }, earlier[1]) and names() or {}
      end
      return vim.list_extend({ 'clear', 'off', 'on' }, require('querent.history').names(names()))
    end,
    run = function(what, name)
      local history = require('querent.history')
      if not what then
        history.show()
      elseif what == 'off' or what == 'on' or what == 'clear' then
        async.go(history.change, what, name)
      else
        async.go(history.show_of, what)
      end
    end,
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
  explain = {
    text = 'Show how the database would run the statement under the cursor, or in a range. `analyze` runs it and measures each step',
    complete = function()
      return { 'analyze' }
    end,
    run = function(what, _, options)
      if what and what ~= 'analyze' then
        util.warn(('`:Querent explain %s` doesn\'t exist. There is only analyze'):format(what))
      else
        local lines = options.range > 0 and { options.line1, options.line2 } or nil
        require('querent.plan').explain(what and 'measured' or 'shown', lines)
      end
    end,
  },
  file = {
    text = 'Run the whole file, one statement after the other, up to the first error',
    run = function()
      buffers().run_file(vim.api.nvim_get_current_buf())
    end,
  },
  format = {
    text = 'Format the SQL of this file, or with a range the statements in these lines',
    run = function(_, _, options)
      require('querent.format').command(options)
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
  else
    local command = M.commands[words[2]]
    local earlier = vim.list_slice(words, 3, before)
    if command and command.complete and #earlier < (command.words or 1) then
      list = command.complete(earlier)
    end
  end
  return vim.tbl_filter(function(name)
    return vim.startswith(name, typed)
  end, list or {})
end

return M
