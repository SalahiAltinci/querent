--- Buffers with SQL: which connection each one has, its tabs, its keys, and its session.
local async = require('querent.async')
local bar = require('querent.bar')
local client = require('querent.client')
local completion = require('querent.completion')
local connections = require('querent.connections')
local consoles = require('querent.consoles')
local events = require('querent.events')
local float = require('querent.float')
local keys = require('querent.keys')
local memory = require('querent.memory')
local results = require('querent.results')
local run = require('querent.run')
local sessions = require('querent.session')
local util = require('querent.util')

local M = {}

--- For each buffer with a connection: its `session`, and a `problem` in a few words.
M.state = {}
--- The same buffers in the order of their tabs.
local order = {}

--- The tabs. Leaves out a buffer that was deleted a moment ago and isn't forgotten yet.
function M.tabs()
  return vim.tbl_filter(vim.api.nvim_buf_is_valid, order)
end

--- Sessions with an open transaction whose buffer is gone, by file.
local left_behind = {}

local forget

local BAR = '%{%v:lua.require\'querent.bar\'.sql()%}'

local function file_of(buffer)
  local name = vim.api.nvim_buf_get_name(buffer)
  return name ~= '' and vim.bo[buffer].buftype == '' and util.real(name) or nil
end

--- What to call a buffer. Says the folder too when two files have the same name.
function M.title(buffer)
  local file = file_of(buffer)
  if not file then
    return 'no name'
  elseif consoles.connection_of(file) then
    return 'console'
  end
  local name = vim.fs.basename(file)
  for _, other in ipairs(M.tabs()) do
    local its = other ~= buffer and file_of(other)
    if its and vim.fs.basename(its) == name and not consoles.connection_of(its) then
      return vim.fs.basename(vim.fs.dirname(file)) .. '/' .. name
    end
  end
  return name
end

local function label(buffer)
  local title = M.title(buffer)
  return title == 'console' and 'the console' or title
end

local function show_bar(buffer)
  for _, window in ipairs(vim.fn.win_findbuf(buffer)) do
    if not util.is_float(window) then
      vim.api.nvim_set_option_value('winbar', BAR, { win = window, scope = 'local' })
    end
  end
end

local function hide_bar(buffer)
  for _, window in ipairs(vim.fn.win_findbuf(buffer)) do
    if vim.wo[window].winbar == BAR then
      vim.api.nvim_set_option_value('winbar', '', { win = window, scope = 'local' })
    end
  end
end

--- Buffers whose changes Neovim no longer sends to anybody, see `follow_again`.
local cut_off = {}

--- When a buffer changes while it has no language server, Neovim stops looking at its changes but
--- still notes that it does. After the engine has come back, it would know only the old text. No
--- function of Neovim corrects that note.
local function follow_again(buffer)
  if not cut_off[buffer] then
    return
  end
  cut_off[buffer] = nil
  local function upvalue(work, wanted)
    for index = 1, 60 do
      local name, value = debug.getupvalue(work, index)
      if name == wanted or not name then
        return value
      end
    end
  end
  local start = upvalue(vim.lsp.buf_attach_client, 'buf_attach')
  local noted = type(start) == 'function' and upvalue(start, 'attached_buffers')
  if type(noted) == 'table' then
    noted[buffer] = nil
  end
end

table.insert(client.when_gone, function()
  for buffer in pairs(M.state) do
    if vim.api.nvim_buf_is_loaded(buffer) then
      vim.api.nvim_buf_attach(buffer, false, {
        -- The same question at the same moment as in Neovim.
        on_lines = function()
          if #vim.lsp.get_clients({ bufnr = buffer }) == 0 then
            cut_off[buffer] = true
          end
          return true
        end,
      })
    end
  end
end)

local PROBLEMS = { [client.LOCKED] = 'locked', [client.NOT_FOUND] = 'missing', [client.GONE] = 'no engine' }

--- Tells the engine about the connection of a buffer, for completion and marks. Has to be called
--- with `async.go`.
local function attach(buffer, quiet)
  local running, problem = client.get()
  local err = problem
  if running and vim.api.nvim_buf_is_valid(buffer) and M.state[buffer] then
    local uri = vim.uri_from_bufnr(buffer)
    local before = M.state[buffer].uri
    if before and before ~= uri then
      -- Neovim misses it when a buffer gets its first name.
      running:notify('textDocument/didClose', { textDocument = { uri = before } })
      if vim.lsp.buf_is_attached(buffer, running.id) then
        vim.lsp.buf_detach_client(buffer, running.id)
      end
    end
    M.state[buffer].uri = uri
    follow_again(buffer)
    vim.lsp.buf_attach_client(buffer, running.id)
    completion.enable(buffer, running)
    local _
    _, err = client.request('querent/attach', {
      uri = uri,
      connection = M.state[buffer].session.connection,
    }, { buffer = buffer, quiet = quiet })
  end
  local state = M.state[buffer]
  if not state then
    return false
  end
  state.problem = err and (PROBLEMS[err.code] or 'not usable') or nil
  if err and not (quiet and err.code == client.LOCKED) then
    util.warn(client.describe(err))
  end
  bar.redraw()
  return err == nil
end

local function map(buffer)
  keys.map(buffer, 'sql', {
    run = {
      n = function()
        M.run_statement(buffer)
      end,
      x = function()
        local mode = vim.fn.mode()
        local from, to = vim.fn.getpos('v'), vim.fn.getpos('.')
        vim.api.nvim_feedkeys(vim.keycode('<Esc>'), 'nx', false)
        M.run_selection(buffer, mode, { from[2], from[3] }, { to[2], to[3] })
      end,
    },
    run_file = function()
      M.run_file(buffer)
    end,
    cancel = function()
      M.cancel()
    end,
    connection = function()
      M.connect(buffer)
    end,
    next = function()
      M.step(vim.v.count1)
    end,
    previous = function()
      M.step(-vim.v.count1)
    end,
    tabs = function()
      M.pick(vim.v.count)
    end,
    close = function()
      M.close(buffer)
    end,
    help = function()
      keys.help('sql')
    end,
  }, true)
end

--- Gives a buffer a connection. Has to be called with `async.go`.
---
--- - `quiet`: the user has only opened the file
local function set(buffer, connection, quiet)
  local file = file_of(buffer)
  local state = M.state[buffer]
  if not state then
    local session = file and left_behind[file]
    if session and session.connection ~= connection then
      session = nil
    end
    if session then
      left_behind[file] = nil
    end
    state = { session = session or sessions.new(connection, '') }
    M.state[buffer] = state
    table.insert(order, buffer)
  elseif state.session.connection ~= connection then
    sessions.close(state.session)
    state.session.connection = connection
  end
  state.file = file
  state.session.label = label(buffer)
  vim.b[buffer].querent = connection
  if file and not consoles.connection_of(file) then
    memory.set(file, connection)
  end
  map(buffer)
  show_bar(buffer)
  events.emit('sessions')
  if not connections.list then
    connections.load()
  end
  return attach(buffer, quiet)
end

--- Asks what should become of an open transaction before `what` happens. Returns whether it may
--- go on. Has to be called with `async.go`.
function M.settle(session, what)
  -- Most statements are over before anybody could read a question about them.
  for _ = 1, 20 do
    if session.running then
      async.sleep(25)
    end
  end
  if session.running and session.running.class ~= 'read' then
    local choice = async.wait(function(done)
      float.ask({
        title = what,
        lines = { ('A statement is still running on %s, in %s:'):format(session.connection, session.label), '', '  ' .. util.shorten(util.one_line(session.running.sql), 70) },
        choices = { { key = 'c', text = 'Cancel the statement', value = 'cancel' } },
        no = 'Wait for it, change nothing',
      }, done)
    end)
    if not choice then
      return false
    end
    sessions.cancel(session)
    sessions.wait(session)
  end
  if session.transaction ~= 'open' then
    return true
  end
  local how = async.wait(function(done)
    float.ask({
      title = what,
      lines = {
        ('%s has an open transaction on %s.'):format(session.label:gsub('^the ', 'The '), session.connection),
        'Its changes aren\'t kept yet.',
      },
      choices = {
        { key = 'c', text = 'Commit: keep the changes', value = 'commit' },
        { key = 'r', text = 'Roll back: undo them', value = 'rollback' },
      },
      no = 'Stay here, change nothing',
      danger = connections.is_production(session.connection),
    }, done)
  end)
  return how ~= nil and run.end_transaction(session, how)
end

--- Lets the user pick a connection for a buffer, or takes the one with this name. Returns whether
--- it has one now. Has to be called with `async.go`.
local function choose(buffer, name)
  local state = M.state[buffer]
  local current = state and state.session.connection
  name = name or connections.pick(('Connection for %s'):format(M.title(buffer)), current)
  if not name or not vim.api.nvim_buf_is_valid(buffer) then
    return false
  end
  if name == current and not state.problem then
    return true
  end
  if state and name ~= current then
    if not M.settle(state.session, ('Use %s here'):format(name)) then
      return false
    end
    run.clear(buffer)
  end
  if vim.bo[buffer].filetype == '' then
    vim.bo[buffer].filetype = 'sql'
  end
  return set(buffer, name)
end

--- Whether this is a buffer of the user's in which SQL makes sense.
local function is_usable(buffer)
  if vim.bo[buffer].buftype ~= '' then
    util.warn('this window has no file with SQL. `:Querent console` opens one')
    return false
  end
  return true
end

function M.connect(buffer, name)
  if is_usable(buffer) then
    async.go(choose, buffer, name)
  end
end

--- The session of a buffer. Asks for a connection if it has none.
local function session_of(buffer)
  if not M.state[buffer] then
    if not is_usable(buffer) or not choose(buffer) then
      return nil
    end
  end
  return M.state[buffer].session
end

-- Running

--- Whether the statements are what the buffer says. Everything that runs has to be what the user
--- sees, whatever goes wrong between Neovim and the engine.
local function is_current(buffer, statements)
  for _, statement in ipairs(statements) do
    local from, to = statement.range.start, statement.range['end']
    local ok, lines =
      pcall(vim.api.nvim_buf_get_text, buffer, from.line, from.character, to.line, to.character, {})
    if not ok or table.concat(lines, '\n') ~= statement.text:gsub('\r\n', '\n') then
      return false
    end
  end
  return true
end

local function ask_and_run(buffer, method, params)
  async.go(function()
    local session = session_of(buffer)
    if not session then
      return
    end
    -- After the engine has ended, or for a buffer whose key was locked.
    local running, problem = client.get()
    if running and not vim.lsp.buf_is_attached(buffer, running.id) then
      attach(buffer)
    elseif not running then
      util.warn(problem.message)
      return
    end
    params.uri = vim.uri_from_bufnr(buffer)
    for try = 1, 2 do
      local found, err = client.request(method, params, { buffer = buffer })
      if not found then
        util.warn(client.describe(err))
        return
      end
      if M.state[buffer].problem then
        attach(buffer)
      end
      if method == 'querent/statementAt' then
        found = found.range and { found } or {}
      end
      if is_current(buffer, found) then
        run.run(session, found, { buffer = buffer })
        return
      end
      running = client.get()
      if try == 1 and running then
        -- Sends the whole text again.
        vim.lsp.buf_detach_client(buffer, running.id)
        attach(buffer)
      end
    end
    util.warn('the text has changed in the meantime, so nothing was run. Try again')
  end)
end

function M.run_statement(buffer)
  -- The engine counts bytes, as Neovim does, because both can.
  local cursor = vim.api.nvim_win_get_cursor(0)
  ask_and_run(buffer, 'querent/statementAt', {
    position = { line = cursor[1] - 1, character = cursor[2] },
  })
end

function M.run_file(buffer)
  ask_and_run(buffer, 'querent/statements', {})
end

--- Runs the statements in some lines, from 1.
function M.run_lines(buffer, first, last)
  ask_and_run(buffer, 'querent/statements', {
    range = {
      start = { line = first - 1, character = 0 },
      ['end'] = { line = last, character = 0 },
    },
  })
end

--- Runs a selection. Positions are a line and a byte, from 1.
function M.run_selection(buffer, mode, from, to)
  if from[1] > to[1] or (from[1] == to[1] and from[2] > to[2]) then
    from, to = to, from
  end
  if mode ~= 'v' then
    M.run_lines(buffer, from[1], to[1])
    return
  end
  local line = vim.api.nvim_buf_get_lines(buffer, to[1] - 1, to[1], false)[1] or ''
  -- The last character belongs to the selection, with all its bytes.
  local last = math.min(to[2], #line)
  if last > 0 then
    last = last + vim.str_utf_end(line, last)
  end
  ask_and_run(buffer, 'querent/statements', {
    range = {
      start = { line = from[1] - 1, character = from[2] - 1 },
      ['end'] = { line = to[1] - 1, character = last },
    },
  })
end

--- The session that a command means: the one of the buffer, or of the results on the screen.
function M.current_session()
  local buffer = vim.api.nvim_get_current_buf()
  local tab = results.tab_of(buffer)
  if tab then
    return tab.session
  end
  local state = M.state[buffer]
  if state then
    return state.session
  end
  local window = results.window()
  tab = window and results.tab_of(vim.api.nvim_win_get_buf(window))
  return tab and tab.session
end

function M.cancel()
  local session = M.current_session()
  if not (session and sessions.cancel(session)) then
    util.say('nothing is running')
  end
end

function M.end_transaction(how)
  local session = M.current_session()
  if not session then
    util.say('there is no open transaction')
    return
  end
  if session.running then
    util.warn('a statement is still running')
    return
  end
  async.go(run.end_transaction, session, how)
end

-- Tabs

--- Shows a buffer in a window, in place of the one that is there.
function M.show(buffer, window)
  window = window or vim.api.nvim_get_current_win()
  if vim.api.nvim_win_is_valid(window) and vim.api.nvim_buf_is_valid(buffer) then
    vim.api.nvim_win_set_buf(window, buffer)
    show_bar(buffer)
  end
end

local function place_of(buffer)
  for index, other in ipairs(order) do
    if other == buffer then
      return index
    end
  end
end

function M.step(by)
  local tabs = M.tabs()
  local place = place_of(vim.api.nvim_get_current_buf())
  if place then
    M.show(tabs[(place - 1 + by) % #tabs + 1])
  elseif #tabs > 0 then
    vim.api.nvim_set_current_win(util.main_window())
    M.show(tabs[1])
  end
end

--- Goes to a tab by its place, or lets the user pick one.
function M.pick(place)
  if place > 0 then
    local buffer = M.tabs()[place]
    if buffer then
      M.show(buffer)
    end
    return
  end
  local items, widest = {}, 0
  for _, buffer in ipairs(M.tabs()) do
    widest = math.max(widest, util.width(M.title(buffer)))
  end
  for index, buffer in ipairs(M.tabs()) do
    local name = M.state[buffer].session.connection
    local title = M.title(buffer)
    local parts = {
      { ('%2d '):format(index), 'QuerentDim' },
      { title .. (' '):rep(widest + 2 - util.width(title)) },
      { name .. '  ' },
    }
    if connections.is_production(name) then
      table.insert(parts, { ' PRODUCTION ', 'QuerentProduction' })
    end
    table.insert(items, { text = title .. ' ' .. name, parts = parts, buffer = buffer })
  end
  local current = place_of(vim.api.nvim_get_current_buf())
  require('querent.picker').pick({
    title = 'Files with a connection',
    items = items,
    selected = current,
    empty = 'No file has a connection yet.',
  }, function(item)
    if item then
      vim.api.nvim_set_current_win(util.main_window())
      M.show(item.buffer)
    end
  end)
end

--- Closes the tab of a buffer. Its windows stay and show another one.
function M.close(buffer)
  local state = M.state[buffer]
  if not state then
    return
  end
  async.go(function()
    if not M.settle(state.session, 'Close ' .. M.title(buffer)) then
      return
    end
    local file = file_of(buffer)
    if file and consoles.connection_of(file) then
      consoles.save(buffer)
    end
    if vim.bo[buffer].modified then
      local choice = async.wait(function(done)
        float.ask({
          title = 'Close ' .. M.title(buffer),
          lines = { ('%s has changes that aren\'t saved.'):format(M.title(buffer)) },
          choices = {
            { key = 's', text = 'Save them', value = 'save' },
            { key = 'd', text = 'Throw them away', value = 'discard' },
          },
          no = 'Stay here',
        }, done)
      end)
      if not choice then
        return
      elseif choice == 'save' then
        local ok, problem = pcall(vim.api.nvim_buf_call, buffer, function()
          vim.cmd.write()
        end)
        if not ok then
          util.warn('it could not be saved: ' .. tostring(problem))
          return
        end
      end
    end
    local place = place_of(buffer)
    if not place then
      return
    end
    local other = order[place + 1] or order[place - 1]
    for _, window in ipairs(vim.fn.win_findbuf(buffer)) do
      if not other then
        other = vim.api.nvim_create_buf(true, false)
      end
      M.show(other, window)
    end
    vim.api.nvim_buf_delete(buffer, { force = true })
    forget(buffer)
  end)
end

--- Forgets a buffer that is gone. An open transaction stays, so that nothing is lost by a
--- `:bdelete` that nobody can stop.
function forget(buffer)
  local state = M.state[buffer]
  if not state then
    return
  end
  local place = place_of(buffer)
  if place then
    table.remove(order, place)
  end
  M.state[buffer] = nil
  results.drop(state.session)
  if state.file and state.session.transaction == 'open' then
    left_behind[state.file] = state.session
    util.warn(
      ('%s still has an open transaction on %s. Open the file again to commit it or roll it back'):format(
        state.session.label,
        state.session.connection
      )
    )
  else
    sessions.drop(state.session)
  end
  events.emit('sessions')
end

--- After a connection got another name.
function M.rename(old, new)
  for buffer, state in pairs(M.state) do
    if state.session.connection == old then
      state.session.connection = new
      vim.b[buffer].querent = new
      async.go(attach, buffer, true)
    end
  end
end

-- What happens to buffers

local group = vim.api.nvim_create_augroup('querent.buffers', {})

--- Called for each buffer with SQL. Gives it the connection from the last time.
function M.opened(buffer)
  if M.state[buffer] then
    -- The file was read again, and with it everything that belongs to its type.
    map(buffer)
    show_bar(buffer)
    return
  end
  local file = vim.api.nvim_buf_is_valid(buffer) and file_of(buffer)
  if not file then
    return
  end
  local console = consoles.connection_of(file)
  if console then
    consoles.set_up(buffer)
  end
  local connection = console or memory.get(file)
  if connection then
    async.go(set, buffer, connection, true)
  end
end

vim.api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function(event)
    if M.state[event.buf] then
      show_bar(event.buf)
    end
  end,
})

vim.api.nvim_create_autocmd('BufEnter', {
  group = group,
  callback = function(event)
    local state = M.state[event.buf]
    if state and not util.is_float(0) then
      results.follow(state.session)
    end
  end,
})

vim.api.nvim_create_autocmd('BufDelete', {
  group = group,
  callback = vim.schedule_wrap(function(event)
    -- The first `:write` of a buffer without a name also claims to delete it.
    if not vim.api.nvim_buf_is_valid(event.buf) or not vim.api.nvim_buf_is_loaded(event.buf) then
      forget(event.buf)
    end
  end),
})

vim.api.nvim_create_autocmd({ 'TextChanged', 'TextChangedI' }, {
  group = group,
  callback = function(event)
    if M.state[event.buf] then
      run.clear(event.buf)
    end
  end,
})

--- After `:saveas`, or the first `:write` of a buffer without a name.
vim.api.nvim_create_autocmd({ 'BufFilePost', 'BufWritePost' }, {
  group = group,
  -- Neovim's language server client tells the engine about the new name in the same event.
  callback = vim.schedule_wrap(function(event)
    local state = M.state[event.buf]
    if state and vim.api.nvim_buf_is_valid(event.buf) and state.file ~= file_of(event.buf) then
      async.go(set, event.buf, state.session.connection, true)
    end
  end),
})

--- The engine ends with `querent stop`. Typing brings it back for completion.
vim.api.nvim_create_autocmd('InsertEnter', {
  group = group,
  callback = function(event)
    if M.state[event.buf] and not client.is_running() then
      async.go(attach, event.buf, true)
    end
  end,
})

table.insert(client.when_started, function()
  for buffer in pairs(M.state) do
    if vim.api.nvim_buf_is_loaded(buffer) then
      async.go(attach, buffer, true)
    end
  end
end)

events.on('connections', function()
  -- The key is open now, or a connection is there again.
  if not connections.locked then
    for _, state in pairs(M.state) do
      if state.problem == 'locked' then
        state.problem = nil
      end
    end
  end
end)

--- Takes the connection away from a buffer.
function M.disconnect(buffer)
  local state = M.state[buffer]
  if not state then
    return
  end
  async.go(function()
    if not M.settle(state.session, 'Disconnect ' .. M.title(buffer)) then
      return
    end
    hide_bar(buffer)
    keys.unmap(buffer)
    completion.disable(buffer)
    run.clear(buffer)
    vim.b[buffer].querent = nil
    if state.file then
      memory.set(state.file, nil)
    end
    forget(buffer)
  end)
end

return M
