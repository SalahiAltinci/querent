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
local reopen = require('querent.reopen')
local results = require('querent.results')
local run = require('querent.run')
local sessions = require('querent.session')
local typing = require('querent.typing')
local util = require('querent.util')

local M = {}

--- Files of these types are SQL. Any other can have a connection too, if the user chooses one.
M.FILETYPES = { 'sql', 'mysql', 'plsql' }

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
--- Buffers that were told that they have no connection yet.
local bare = {}

local forget

--- When the last keys were typed, and which ones: the present one and the one before.
local typed = { at = 0, before = 0, key = '', last = '' }
vim.on_key(function(_, key)
  if key ~= '' then
    typed.before, typed.at = typed.at, vim.uv.hrtime()
    typed.last, typed.key = typed.key, key
  end
end)

--- Whether somebody has gone to an entry in the list of completion with the key before this one.
local function has_chosen()
  local arrows = vim.tbl_map(vim.keycode, { '<C-n>', '<C-p>', '<Down>', '<Up>' })
  return vim.fn.pumvisible() == 1 and vim.list_contains(arrows, typed.last)
end

local BAR = '%{%v:lua.require\'querent.bar\'.sql()%}'

local function file_of(buffer)
  local name = vim.api.nvim_buf_get_name(buffer)
  return name ~= '' and vim.bo[buffer].buftype == '' and util.real(name) or nil
end

--- What to call a file next to others. Says the folder too when two have the same name.
local function title_of(file, others)
  if consoles.connection_of(file) then
    return consoles.title(file)
  end
  local name = vim.fs.basename(file)
  for _, its in ipairs(others) do
    if its ~= file and vim.fs.basename(its) == name and not consoles.connection_of(its) then
      return vim.fs.basename(vim.fs.dirname(file)) .. '/' .. name
    end
  end
  return name
end

--- The files of all tabs.
local function files_of_tabs()
  local files = {}
  for _, buffer in ipairs(M.tabs()) do
    table.insert(files, file_of(buffer))
  end
  return files
end

--- What to call a buffer.
function M.title(buffer)
  local file = file_of(buffer)
  return file and title_of(file, files_of_tabs()) or 'no name'
end

local function label(buffer)
  local title = M.title(buffer)
  local file = file_of(buffer)
  return file and consoles.connection_of(file) and 'the ' .. title or title
end

local function show_bar(buffer)
  for _, window in ipairs(vim.fn.win_findbuf(buffer)) do
    if not util.is_float(window) and not util.role(window) then
      local before = vim.wo[window].winbar
      -- Without a connection there is nothing that has to be there, so a bar of the user stays.
      if before ~= BAR and (before == '' or not bare[buffer]) then
        -- Neovim gives the global one back by itself, but not one of this window.
        vim.w[window].querent_winbar = before ~= vim.go.winbar and { buffer, before } or nil
        vim.api.nvim_set_option_value('winbar', BAR, { win = window, scope = 'local' })
      end
    end
  end
end

local function hide_bar(buffer)
  for _, window in ipairs(vim.fn.win_findbuf(buffer)) do
    if vim.wo[window].winbar == BAR then
      local before = vim.w[window].querent_winbar
      vim.api.nvim_set_option_value(
        'winbar',
        before and before[1] == buffer and before[2] or '',
        { win = window, scope = 'local' }
      )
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

--- Buffers that the engine knows, or knew when it ended.
local known = {}

--- Notices the change that makes Neovim stop.
local function watch(buffer)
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

table.insert(client.when_gone, function()
  for buffer in pairs(known) do
    watch(buffer)
  end
end)

--- Tells the engine that a buffer is none of its business any more.
local function detach(buffer)
  local id = known[buffer]
  if id and vim.api.nvim_buf_is_loaded(buffer) and vim.lsp.buf_is_attached(buffer, id) then
    vim.lsp.buf_detach_client(buffer, id)
    watch(buffer)
  end
end

local PROBLEMS = { [client.LOCKED] = 'locked', [client.NOT_FOUND] = 'missing', [client.GONE] = 'no engine' }

--- Tells the engine about the connection of a buffer, for completion and marks. Has to be called
--- with `async.go`.
local function attach(buffer, quiet)
  if not M.state[buffer] then
    -- Disconnected meanwhile. An engine that has just been stopped isn't started again for it.
    return false
  end
  local running, problem = client.get()
  local err = problem
  if running and vim.api.nvim_buf_is_valid(buffer) and M.state[buffer] then
    local uri = vim.uri_from_bufnr(buffer)
    local before = M.state[buffer].uri
    if before and before ~= uri then
      -- Neovim misses it when a buffer gets its first name.
      running:notify('textDocument/didClose', { textDocument = { uri = before } })
      detach(buffer)
    end
    M.state[buffer].uri = uri
    follow_again(buffer)
    vim.lsp.buf_attach_client(buffer, running.id)
    known[buffer] = running.id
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

local function also_while_typing(work)
  return { n = work, i = work }
end

--- A click into the rows or into the list of connections ends typing in the file. Neovim would stay in
--- insert mode, where nothing works there: letters are keys, and nothing can be changed.
local function map_click(buffer)
  -- The first click in there can be the second one for Neovim.
  for _, click in ipairs({ '<LeftMouse>', '<2-LeftMouse>', '<3-LeftMouse>', '<4-LeftMouse>' }) do
    local is_taken = vim.api.nvim_buf_call(buffer, function()
      return vim.fn.maparg(click, 'i') ~= ''
    end)
    if not is_taken then
      vim.keymap.set('i', click, function()
        local window = vim.fn.getmousepos().winid
        return window ~= 0 and util.role(window) and '<Esc><LeftMouse>' or click
      end, { buffer = buffer, expr = true, desc = 'Querent: Go there' })
    end
  end
end

local function map(buffer)
  keys.map(buffer, 'sql', {
    run = {
      n = function()
        M.run_statement(buffer)
      end,
      x = function()
        M.run_selection(buffer)
      end,
    },
    run_file = function()
      M.run_file(buffer)
    end,
    run_always = {
      n = function()
        M.run_statement(buffer)
      end,
      x = function()
        M.run_selection(buffer)
      end,
      i = function()
        M.run_while_typing(buffer)
      end,
    },
    run_typing = {
      i = function()
        -- A terminal without bracketed paste sends a pasted line break as the same key. Half a
        -- statement would run then. So a key that comes with others is a line break.
        local is_pasted = typed.at - typed.before < 10000000 or vim.fn.getchar(1) ~= 0
        if is_pasted then
          -- With a list of completion open, a line break alone takes its first entry.
          local close = vim.fn.pumvisible() == 0 and '' or has_chosen() and '<C-y>' or '<C-e>'
          vim.api.nvim_feedkeys(vim.keycode(close) .. '\n', 'ni', false)
        else
          M.run_while_typing(buffer)
        end
      end,
    },
    cancel = {
      n = function()
        M.cancel()
      end,
      -- Neovim's own keys for SQL begin with this one and would wait for more.
      i = function()
        if not M.cancel(true) then
          vim.api.nvim_feedkeys(vim.keycode('<Esc>'), 'n', false)
        end
      end,
    },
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
    history = function()
      require('querent.history').show()
    end,
    history_always = also_while_typing(function()
      require('querent.history').show()
    end),
    table = function()
      M.go_to_table(buffer)
    end,
    table_always = also_while_typing(function()
      M.go_to_table(buffer)
    end),
    help = function()
      keys.help('sql')
    end,
  }, true)
  map_click(buffer)
  require('querent.format').map(buffer)
end

--- Neovim's file type for SQL has its own completion, which needs another plugin. Its keys are
--- behind `Ctrl-C`, so that this key does nothing for a second, and on the arrows.
local function free_keys(buffer)
  for _, mapping in ipairs(vim.api.nvim_buf_get_keymap(buffer, 'i')) do
    if (mapping.rhs or ''):find('sqlcomplete#', 1, true) then
      vim.keymap.del('i', mapping.lhs, { buffer = buffer })
    end
  end
end

--- Says in the bar of a file with SQL that it has no connection, and lets one key choose it.
local function offer(buffer)
  if not require('querent.config').options.hints or M.state[buffer] then
    return
  end
  bare[buffer] = true
  keys.map(buffer, 'sql', {
    -- Asks for the connection first.
    run = function()
      M.run_statement(buffer)
    end,
    connection = function()
      M.connect(buffer)
    end,
    run_always = also_while_typing(function()
      M.run_statement(buffer)
    end),
    -- These work without one.
    history_always = also_while_typing(function()
      require('querent.history').show()
    end),
    table_always = also_while_typing(function()
      util.say('a file without a connection has no tables')
    end),
    history = function()
      require('querent.history').show()
    end,
    tabs = function()
      M.pick(vim.v.count)
    end,
    help = function()
      keys.help('sql')
    end,
  }, true)
  show_bar(buffer)
end

--- Gives a buffer a connection. Has to be called with `async.go`.
---
--- - `quiet`: the user has only opened the file
local function set(buffer, connection, quiet)
  local file = file_of(buffer)
  local state = M.state[buffer]
  if not state then
    local session = file and left_behind[file]
    if session and session.connection == connection then
      left_behind[file] = nil
    else
      session = nil
    end
    state = { session = session or sessions.new(connection, '') }
    M.state[buffer] = state
    bare[buffer] = nil
    table.insert(order, buffer)
  elseif state.session.connection ~= connection then
    state.session = sessions.replace(state.session, connection)
  end
  state.file = file
  state.session.label = label(buffer)
  vim.b[buffer].querent = connection
  if file and not consoles.connection_of(file) then
    memory.set(file, connection)
  end
  free_keys(buffer)
  map(buffer)
  show_bar(buffer)
  events.emit('sessions')
  if not connections.list then
    connections.load()
  end
  return attach(buffer, quiet)
end

--- Asks everything about a session that has to be known before `what` happens, and does nothing yet:
--- whoever stays after the last question has lost nothing. Returns the answers for `M.carry` and
--- `M.discard`, or nothing when the user wants to stay. Has to be called with `async.go`.
---
--- A question about rows brings them to the front. They stay there for whoever stays because of them,
--- but not after a later question, which is about something else.
function M.decide(session, what)
  local plan = { session = session, what = what, tabs = {} }
  local put_back = require('querent.results').remember()
  for _, tab in ipairs(sessions.unsaved(session)) do
    local choice = require('querent.edit').decide(tab, what)
    if not choice then
      return nil
    end
    table.insert(plan.tabs, { tab = tab, choice = choice })
  end
  -- Most statements are over before anybody could read a question about them.
  for _ = 1, 20 do
    if session.order then
      async.sleep(25)
    end
  end
  if sessions.is_writing(session) then
    local running = session.order.running
    local choice = async.wait(function(done)
      float.ask({
        title = what,
        lines = {
          ('Something that may change data is still running on %s, in %s:'):format(
            session.connection,
            session.label
          ),
          '',
          '  ' .. util.shorten(util.one_line(running and running.sql or '...'), 70),
        },
        choices = { { key = 'c', text = 'Cancel it', value = 'cancel' } },
        no = 'Wait for it, change nothing',
      }, done)
    end)
    if not choice then
      put_back()
      return nil
    end
    plan.cancels = true
  end
  if not M.decide_transaction(plan) then
    put_back()
    return nil
  end
  return plan
end

--- Asks how an open transaction ends. Returns false when the user wants to stay.
function M.decide_transaction(plan)
  local session = plan.session
  if session.transaction ~= 'open' or plan.how then
    return true
  end
  local saves = vim.iter(plan.tabs):any(function(its)
    return its.choice == 'save'
  end)
  plan.how = async.wait(function(done)
    float.ask({
      title = plan.what,
      lines = {
        ('%s has an open transaction on %s.'):format(session.label:gsub('^the ', 'The '), session.connection),
        session.mixed and 'Some of its changes may be kept already.' or 'Its changes aren\'t kept yet.',
      },
      choices = {
        { key = 'c', text = 'Commit: keep the changes', value = 'commit' },
        {
          key = 'r',
          text = 'Roll back: undo them' .. (saves and ', and the rows aren\'t saved either' or ''),
          value = 'rollback',
        },
      },
      no = 'Stay here, change nothing',
      danger = connections.is_production(session.connection),
    }, done)
  end)
  return plan.how ~= nil
end

--- Does what the user has answered, but for throwing changes away. Returns whether all of it has
--- worked. Has to be called with `async.go`.
function M.carry(plan)
  local session = plan.session
  if plan.cancels then
    sessions.cancel(session)
    sessions.wait(session)
  end
  if plan.how == 'rollback' and session.transaction ~= 'idle' then
    -- They would be saved in the transaction that is undone right after that.
    for _, its in ipairs(plan.tabs) do
      its.choice = its.choice == 'save' and 'discard' or its.choice
    end
  end
  for _, its in ipairs(plan.tabs) do
    -- The statements are shown first, and the user can still say no.
    if its.choice == 'save' and not require('querent.edit').save(its.tab) then
      return false
    end
  end
  -- The statement that was running can have begun one.
  if session.transaction ~= 'open' then
    return true
  end
  return M.decide_transaction(plan) and run.end_transaction(session, plan.how)
end

--- The last step, when nothing can keep the user here any more. An answer covers only the changes
--- that were there when it was given. Returns false, and throws nothing away, if one has others now.
function M.discard(plan)
  return M.discard_all({ plan })
end

--- Whether that would be possible now. Says why not.
function M.may_discard_all(plans)
  local edit = require('querent.edit')
  for _, plan in ipairs(plans) do
    for _, its in ipairs(plan.tabs) do
      if its.choice == 'discard' and not edit.may_discard(its.tab) then
        return false
      elseif its.choice ~= 'discard' and its.tab.unsaved > 0 and not its.tab.closed then
        util.warn('the rows have new changes since they were saved. Try once more')
        return false
      end
    end
  end
  return true
end

function M.discard_all(plans)
  if not M.may_discard_all(plans) then
    return false
  end
  for _, plan in ipairs(plans) do
    for _, its in ipairs(plan.tabs) do
      if its.choice == 'discard' then
        require('querent.edit').discard(its.tab)
      end
    end
  end
  return true
end

--- All of it, where no other question can follow. Returns whether `what` may happen.
function M.settle(session, what)
  local plan = M.decide(session, what)
  if not plan or not M.carry(plan) then
    return false
  end
  return M.discard(plan)
end

--- Lets the user pick a connection for a buffer, or takes the one with this name. Returns whether
--- it has one now. Has to be called with `async.go`.
local function choose(buffer, name)
  local state = M.state[buffer]
  local current = state and state.session.connection
  local file = file_of(buffer)
  local is_console = file and consoles.connection_of(file)
  name = name or connections.pick(('Connection for %s'):format(M.title(buffer)), current)
  if not name or not vim.api.nvim_buf_is_valid(buffer) then
    return false
  end
  if is_console and name ~= is_console then
    -- Each connection has its own, so this is going to another one and not a change of this one.
    local window = vim.fn.bufwinid(buffer)
    if window ~= -1 then
      vim.api.nvim_set_current_win(window)
    end
    consoles.open(name)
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

--- The text of a buffer as the engine gets it.
local function text_of(buffer)
  local lines = vim.api.nvim_buf_get_lines(buffer, 0, -1, false)
  return table.concat(lines, vim.bo[buffer].fileformat == 'dos' and '\r\n' or '\n')
end

--- Runs a part of the buffer as it is at this moment: the text is taken before anything else, and
--- nothing that happens later changes what runs or where.
local function order_now(buffer, part)
  -- First, because it counts as a change.
  consoles.keep(buffer)
  local what = { text = part.text or text_of(buffer), position = part.position, range = part.range }
  local tick = vim.b[buffer].changedtick
  local is_typing = vim.startswith(vim.api.nvim_get_mode().mode, 'i')
  local is_ready = false
  what.on_ready = function()
    is_ready = true
  end
  --- Whether nothing has to be asked or started before.
  local is_quick = M.state[buffer] and not M.state[buffer].problem and client.is_running()
  async.go(function()
    local session = session_of(buffer)
    if not session then
      return
    end
    run.run(session, what, { buffer = buffer, tick = tick, is_typing = is_typing, plan = part.plan })
    local state = M.state[buffer]
    local running = client.is_running() and client.get()
    if state and running and (state.problem or not vim.lsp.buf_is_attached(buffer, running.id)) then
      -- The key was locked, or the engine gone. Whoever has just closed the question for the
      -- passphrase isn't asked again: this one would run nothing.
      attach(buffer, true)
    end
    is_ready = true
  end)
  if is_quick then
    -- What somebody types right behind the key is for the window that asks for values, if there is one.
    util.hold(function()
      return is_ready
    end, 300)
  end
end

--- With `how` not the statement at the cursor itself, but its plan, see `plan.lua`.
function M.run_statement(buffer, how)
  -- The engine counts bytes, as Neovim does, because both can.
  local cursor = vim.api.nvim_win_get_cursor(0)
  order_now(buffer, { position = { line = cursor[1] - 1, character = cursor[2] }, plan = how })
end

--- Runs the statement at the cursor and stays in insert mode.
function M.run_while_typing(buffer)
  if has_chosen() then
    -- This entry was chosen, so it belongs to the text. First it, then the statement.
    local run_it = '<C-y><Cmd>lua require(\'querent.buffers\').run_statement(%d)<CR>'
    vim.api.nvim_feedkeys(vim.keycode(run_it:format(buffer)), 'ni', false)
    return
  end
  M.run_statement(buffer)
  if vim.fn.pumvisible() == 1 then
    -- Closes the list and leaves the text as it was when the key came. Before all keys that are
    -- waiting: without a list, this one takes a letter from the line below.
    vim.api.nvim_feedkeys(vim.keycode('<C-e>'), 'ni', false)
  end
end

function M.run_file(buffer)
  order_now(buffer, {})
end

--- Runs the statements in some lines, from 1. With `how`, it shows the plan of the only one.
function M.run_lines(buffer, first, last, how)
  order_now(buffer, {
    range = {
      start = { line = first - 1, character = 0 },
      ['end'] = { line = last, character = 0 },
    },
    plan = how,
  })
end

--- Runs exactly what is selected, and leaves the selection.
function M.run_selection(buffer)
  local mode = vim.fn.mode()
  local options = { type = mode }
  local from, to = vim.fn.getpos('v'), vim.fn.getpos('.')
  local places = vim.fn.getregionpos(from, to, options)
  local texts = vim.fn.getregion(from, to, options)
  local to_the_end = mode == '\22' and vim.fn.winsaveview().curswant == vim.v.maxcol
  util.leave_selection()
  if #places == 0 then
    return
  end
  if mode == 'V' then
    M.run_lines(buffer, places[1][1][2], places[#places][1][2])
    return
  end
  local first, last = places[1][1], places[#places][2]
  if mode == 'v' then
    local line = vim.api.nvim_buf_get_lines(buffer, last[2] - 1, last[2], false)[1] or ''
    local column = math.min(last[3], #line)
    if column > 0 then
      -- The last character belongs to the selection, with all its bytes.
      column = column + vim.str_utf_end(line, column)
    end
    order_now(buffer, {
      range = {
        start = { line = first[2] - 1, character = math.max(0, first[3] - 1) },
        ['end'] = { line = last[2] - 1, character = column },
      },
    })
    return
  end
  -- A block: everything around it becomes spaces, so that all places stay the same.
  local lines = vim.api.nvim_buf_get_lines(buffer, 0, last[2], false)
  for number = 1, first[2] - 1 do
    lines[number] = ''
  end
  for index, place in ipairs(places) do
    local number, column = place[1][2], math.max(1, place[1][3])
    local line = lines[number]
    local part = to_the_end and line:sub(column) or texts[index]
    if line:sub(column, column + #part - 1) ~= part and vim.trim(part) ~= '' then
      util.warn('the block cuts through a tab, so nothing was run. Select it another way')
      return
    end
    lines[number] = (' '):rep(column - 1) .. part
  end
  order_now(buffer, {
    text = table.concat(lines, vim.bo[buffer].fileformat == 'dos' and '\r\n' or '\n'),
  })
end

--- Shows the table or view under the cursor in the list of connections. On everything else, the key
--- does what it does in Neovim, but not while somebody types.
function M.go_to_table(buffer)
  local state, window = M.state[buffer], vim.api.nvim_get_current_win()
  local cursor = vim.api.nvim_win_get_cursor(window)
  local function as_usual()
    if vim.startswith(vim.api.nvim_get_mode().mode, 'i') then
      util.say('there is no table or view at the cursor')
    else
      vim.api.nvim_feedkeys('gd', 'ni', false)
    end
  end
  if not state or state.problem or not client.is_running() then
    as_usual()
    return
  end
  client.send('querent/tableAt', {
    uri = vim.uri_from_bufnr(buffer),
    position = { line = cursor[1] - 1, character = cursor[2] },
  }, { buffer = buffer }, function(found)
    if
      vim.api.nvim_get_current_win() ~= window
      or vim.api.nvim_win_get_buf(window) ~= buffer
      or not vim.deep_equal(vim.api.nvim_win_get_cursor(window), cursor)
    then
      -- The user has gone on.
      return
    elseif found and found.name then
      local place = typing.remember()
      local function show()
        require('querent.sidebar').show_table(state.session.connection, found.schema, found.name, place)
      end
      if place.was_typing then
        -- `q` in the list leads back to this place, so it isn't used up here.
        typing.back(typing.remember(), show, true)
      else
        show()
      end
    elseif found and found.reading then
      util.say(('the tables of `%s` are still being read. Try again in a moment'):format(state.session.connection))
    else
      as_usual()
    end
  end)
end

--- "Go to definition", from Neovim's own menu or a key of the user's, means the same.
client.on_definition = function(connection, table)
  require('querent.sidebar').show_table(connection, table.schema, table.name)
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

--- Cancels what runs. Returns whether there was something.
function M.cancel(quiet)
  local session = M.current_session()
  local worked = session ~= nil and sessions.cancel(session)
  if not worked and not quiet then
    util.say('nothing is running')
  end
  return worked
end

function M.end_transaction(how)
  local session = M.current_session()
  if not session then
    util.say('there is no open transaction')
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

--- Gives a buffer that was opened for that the connection that it had, as a tab at the end.
function M.restore(buffer, connection)
  async.go(set, buffer, connection, true)
end

--- Goes to a tab by its place, or lets the user pick one, also of those that were closed.
function M.pick(place)
  if place > 0 then
    local buffer = M.tabs()[place]
    if buffer then
      M.show(buffer)
    end
    return
  end
  local items, widest = {}, 0
  local closed = reopen.closed()
  local files = files_of_tabs()
  for _, its in ipairs(closed) do
    table.insert(files, its.file)
  end
  widest = #files < #M.tabs() + #closed and #'no name' or 0
  for _, file in ipairs(files) do
    widest = math.max(widest, util.width(title_of(file, files)))
  end
  for index, buffer in ipairs(M.tabs()) do
    local name = M.state[buffer].session.connection
    local file = file_of(buffer)
    local title = file and title_of(file, files) or 'no name'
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
  for _, its in ipairs(closed) do
    local title = title_of(its.file, files)
    table.insert(items, {
      text = title .. ' ' .. its.connection .. ' closed',
      parts = {
        { '   ' .. title .. (' '):rep(widest + 2 - util.width(title)), 'QuerentDim' },
        { its.connection .. '  ', 'QuerentDim' },
        its.swap and { 'has unsaved text', 'QuerentWarning' } or { 'closed ' .. util.when(its.at), 'QuerentDim' },
        { connections.is_production(its.connection) and '  PRODUCTION' or '', 'QuerentError' },
      },
      closed = its,
    })
  end
  local current = place_of(vim.api.nvim_get_current_buf())
  require('querent.picker').pick({
    title = 'Files with a connection',
    items = items,
    selected = current,
    empty = 'No file has a connection yet.',
  }, function(item)
    if item and item.closed then
      reopen.open_closed(item.closed)
    elseif item then
      vim.api.nvim_set_current_win(util.main_window())
      M.show(item.buffer)
    end
  end)
end

--- Closes the tab of a buffer. Its windows stay and show another one. Calls `after` when it is closed.
function M.close(buffer, after)
  local state = M.state[buffer]
  if not state then
    return
  end
  async.go(function()
    local plan = M.decide(state.session, 'Close ' .. M.title(buffer))
    if not plan then
      return
    end
    local file = file_of(buffer)
    if file and consoles.connection_of(file) then
      consoles.save(buffer)
    end
    local choice
    if vim.bo[buffer].modified then
      choice = async.wait(function(done)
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
      end
    end
    if not M.carry(plan) then
      return
    end
    if choice == 'save' then
      local ok, problem = pcall(vim.api.nvim_buf_call, buffer, function()
        vim.cmd.write()
      end)
      if not ok then
        util.warn('it could not be saved: ' .. tostring(problem))
        return
      end
    end
    if not M.discard(plan) then
      return
    end
    if file and consoles.connection_of(file) then
      consoles.clean_up(buffer)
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
    forget(buffer)
    vim.api.nvim_buf_delete(buffer, { force = true })
    if after then
      after()
    end
  end)
end

--- Forgets a buffer that is gone. An open transaction stays, so that nothing is lost by a
--- `:bdelete` that nobody can stop.
---
--- - `keeps_file`: only its connection is gone
function forget(buffer, keeps_file)
  local state = M.state[buffer]
  if not state then
    return
  end
  if state.file and not keeps_file then
    reopen.closed_now(state.file, state.session.connection, buffer)
  end
  local place = place_of(buffer)
  if place then
    table.remove(order, place)
  end
  M.state[buffer] = nil
  local session = state.session
  results.drop(session)
  if not sessions.has_changes(session) then
    sessions.drop(session)
  elseif state.file then
    left_behind[state.file] = session
    util.warn(
      (
        session.transaction == 'idle'
          and '%s still has rows with changes on %s that aren\'t saved. Open the file again and `:Querent results` to save them'
        or '%s still has an open transaction on %s. Open the file again to commit it or roll it back'
      ):format(session.label, session.connection)
    )
  else
    -- Nothing leads back to it, so the question comes now.
    async.go(function()
      if M.settle(session, 'A deleted buffer') then
        sessions.drop(session)
      else
        util.warn(
          (
            session.transaction == 'idle'
              and 'the changes on %s stay unsaved, without a file. Leaving Neovim asks again'
            or 'the transaction on %s stays open, without a file. Leaving Neovim asks again'
          ):format(session.connection)
        )
      end
    end)
  end
  events.emit('sessions')
end

--- After a connection got another name.
function M.rename(old, new)
  for buffer, state in pairs(M.state) do
    if state.session.connection == old then
      state.session = sessions.replace(state.session, new)
      for _, tab in ipairs(state.session.tabs) do
        tab.connection = tab.connection == old and new or tab.connection
      end
      vim.b[buffer].querent = new
      async.go(attach, buffer, true)
    end
  end
  for _, session in ipairs(vim.list_extend({}, sessions.all)) do
    if session.connection == old then
      sessions.drop(session)
    end
  end
  for file, session in pairs(left_behind) do
    if session.closed then
      left_behind[file] = nil
    end
  end
  events.emit('connections')
end

-- What happens to buffers

local group = vim.api.nvim_create_augroup('querent.buffers', {})

--- Called for each buffer with SQL. Gives it the connection from the last time.
function M.opened(buffer)
  if M.state[buffer] then
    -- The file was read again, and with it everything that belongs to its type.
    free_keys(buffer)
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
  elseif vim.list_contains(M.FILETYPES, vim.bo[buffer].filetype) then
    offer(buffer)
  end
end

--- Whether the bar of a buffer says that it has no connection.
function M.is_bare(buffer)
  return bare[buffer] == true
end

vim.api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function(event)
    if M.state[event.buf] or bare[event.buf] then
      show_bar(event.buf)
    end
  end,
})

--- `:edit` in the list of connections or in the results would put the file there. It goes into a
--- window for files instead.
vim.api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function(event)
    local window = vim.api.nvim_get_current_win()
    local role = util.role(window)
    if not role or vim.api.nvim_win_get_buf(window) ~= event.buf then
      return
    elseif vim.api.nvim_buf_get_name(event.buf):find('^querent://') then
      return
    end
    vim.schedule(function()
      if not vim.api.nvim_win_is_valid(window) or vim.api.nvim_win_get_buf(window) ~= event.buf then
        return
      end
      local cursor = vim.api.nvim_win_get_cursor(window)
      if role == 'sidebar' then
        require('querent.sidebar').restore(window)
      else
        results.restore(window)
      end
      local main = util.main_window()
      vim.api.nvim_set_current_win(main)
      vim.api.nvim_win_set_buf(main, event.buf)
      pcall(vim.api.nvim_win_set_cursor, main, cursor)
      if M.state[event.buf] or bare[event.buf] then
        show_bar(event.buf)
      end
    end)
  end,
})

vim.api.nvim_create_autocmd('BufEnter', {
  group = group,
  callback = function(event)
    if util.is_float(0) then
      return
    end
    local state = M.state[event.buf]
    if state then
      results.follow(state.session)
    elseif bare[event.buf] then
      results.follow(nil)
    end
  end,
})

vim.api.nvim_create_autocmd('BufDelete', {
  group = group,
  callback = vim.schedule_wrap(function(event)
    -- The first `:write` of a buffer without a name also claims to delete it.
    if not vim.api.nvim_buf_is_valid(event.buf) or not vim.api.nvim_buf_is_loaded(event.buf) then
      bare[event.buf], known[event.buf] = nil, nil
      forget(event.buf)
    end
  end),
})

-- The last one while the menu of the completion is open.
vim.api.nvim_create_autocmd({ 'TextChanged', 'TextChangedI', 'TextChangedP' }, {
  group = group,
  callback = function(event)
    -- Formatting leaves every word where it was, and saving changes no text: what became of the
    -- statements stays.
    local formatted = M.state[event.buf] and require('querent.format').is_formatted(event.buf)
    if M.state[event.buf] and not formatted and not consoles.is_only_saved(event.buf) then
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
    detach(buffer)
    hide_bar(buffer)
    keys.unmap(buffer)
    completion.disable(buffer)
    run.clear(buffer)
    vim.b[buffer].querent = nil
    if state.file then
      memory.set(state.file, nil)
    end
    forget(buffer, true)
    offer(buffer)
    require('querent.format').map(buffer)
  end)
end

return M
