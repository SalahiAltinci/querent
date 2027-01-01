--- What the tests of the plugin share: folders, an engine, a database, and Neovims to drive.
local M = {}

--- Checks in here wait this long for the screen to show something. Only a failure takes that long. With
--- several checks on one computer, the catalog of Oracle alone has taken more than 15 seconds.
local PATIENCE = 60000

local open = {}
local program, environment

local function sh(command, input)
  local answer = vim.system(command, { env = environment, stdin = input, text = true, timeout = 60000 }):wait()
  if answer.code ~= 0 then
    error(('%s: %s%s'):format(table.concat(command, ' '), answer.stdout, answer.stderr))
  end
  return answer.stdout
end

--- Runs `querent` as in a shell.
function M.querent(...)
  return sh({ program, ... })
end

--- - `more`: other lines for its file
--- - `host`, `port`, `database`: instead of the usual ones
local function profile(options)
  return table.concat({
    'kind = "postgres"',
    ('host = "%s"'):format(options.host or '127.0.0.1'),
    ('port = %d'):format(options.port or 54329),
    ('database = "%s"'):format(options.database or M.database),
    'user = "querent"',
    'password = "querent"',
    options.more or '',
  }, '\n')
end

function M.add_connection(name, more, options)
  options = vim.tbl_extend('force', { more = more }, options or {})
  sh({ program, 'connection', 'add', name, '--stdin' }, profile(options))
end

--- A connection from the lines of its file.
function M.add_lines(name, lines)
  sh({ program, 'connection', 'add', name, '--stdin' }, table.concat(lines, '\n'))
end

--- As if somebody had used `querent connection edit` in a terminal.
function M.edit_connection(name, more, options)
  options = vim.tbl_extend('force', { more = more }, options or {})
  sh({ program, 'connection', 'edit', name, '--stdin', '--yes' }, profile(options))
end

local databases = {}

--- Another database, whose name ends with `tail`.
function M.other_database(tail)
  local name = M.database .. tail
  if not databases[name] then
    databases[name] = true
    M.querent('run', 'test-postgres', 'create database ' .. name)
  end
  return name
end

--- A port that leads to the database, but only after some time.
function M.slow_port(delay)
  local server = assert(vim.uv.new_tcp())
  assert(server:bind('127.0.0.1', 0))
  server:listen(16, function()
    local client, database = vim.uv.new_tcp(), vim.uv.new_tcp()
    server:accept(client)
    local timer = vim.uv.new_timer()
    timer:start(delay, 0, function()
      timer:close()
      database:connect('127.0.0.1', 54329, function()
        for from, to in pairs({ [client] = database, [database] = client }) do
          from:read_start(function(_, data)
            if data then
              to:write(data)
            elseif not to:is_closing() then
              to:close()
            end
          end)
        end
      end)
    end)
  end)
  return server:getsockname().port
end

--- A table `t` with the rows 1 to 10.
function M.fill()
  M.querent('run', 'shop', 'drop table if exists t')
  M.querent('run', 'shop', 'create table t as select generate_series(1, 10) as id')
end

function M.count()
  return tonumber(M.querent('run', 'shop', 'select count(*) from t'):match('%d+'))
end

--- A port that leads to another one, and a function that arms it. Then the next answer with the
--- text `answer` is thrown away, or the one to a `request` with that text, and the connection ends:
--- the server has done its work, and nobody hears of it.
function M.dropping_port(target, wanted)
  local server = assert(vim.uv.new_tcp())
  assert(server:bind('127.0.0.1', 0))
  local armed = false
  local function has(data, text)
    return text ~= nil and data:lower():find(text, 1, true) ~= nil
  end
  server:listen(16, function()
    local client, database = vim.uv.new_tcp(), vim.uv.new_tcp()
    server:accept(client)
    local function close()
      for _, side in ipairs({ client, database }) do
        if not side:is_closing() then
          side:close()
        end
      end
    end
    database:connect('127.0.0.1', target, function()
      local was_asked = false
      client:read_start(function(_, data)
        if data then
          was_asked = was_asked or armed and has(data, wanted.request)
          database:write(data)
        else
          close()
        end
      end)
      database:read_start(function(_, data)
        local is_it = data and armed and (was_asked or has(data, wanted.answer))
        if data and not is_it then
          client:write(data)
        else
          armed = armed and not is_it
          close()
        end
      end)
    end)
  end)
  return server:getsockname().port, function()
    armed = true
  end
end

--- Waits until the database runs a statement that begins with `text`, in small letters. `running` on
--- the screen says less: a session may have to be opened first.
function M.until_it_runs(text)
  local count = ("select count(*) from pg_stat_activity where state = 'active' and datname = '%s' and lower(query) like '%s%%'"):format(
    M.database,
    text
  )
  local limit = vim.uv.hrtime() + PATIENCE * 1000000
  while tonumber(M.querent('run', 'test-postgres', count):match('%d+')) == 0 do
    assert(vim.uv.hrtime() < limit, 'the database never runs ' .. text)
    vim.wait(50)
  end
end

--- Ends the engine of these tests at once, by its number, as a crash would.
function M.kill_engine()
  local process = tonumber(M.querent('status'):match('process%s+(%d+)'))
  assert(process and process > 1, 'the engine does not run')
  vim.uv.kill(process, 'sigkill')
end

--- Ends all sessions of the database, as a server or a firewall can.
function M.disconnect_all()
  M.querent(
    'run',
    'test-postgres',
    ('select pg_terminate_backend(pid) from pg_stat_activity where datname = \'%s\''):format(M.database)
  )
end

local TABLES = [[
create table customers (id int primary key, name text not null, email text, city text);
insert into customers values
  (1, 'Ada', 'ada@example.com', null),
  (2, 'Grace', '', 'null'),
  (3, 'Åsa', 'asa@example.com', 'Malmö');
create table orders (
  id int primary key,
  customer_id int not null references customers,
  price numeric(10,2) not null check (price > 0),
  detail jsonb
);
insert into orders select g, g % 3 + 1, g * 1.5, '{"a": [1, 2.50], "b": null}' from generate_series(1, 120) g;
create view cheap as select * from orders where price < 10;
create function twice(n int) returns int language sql as 'select n * 2';
]]

local others = {}

--- Has the engine of another environment stopped at the end, also when its test fails.
function M.stop_later(env)
  table.insert(others, env)
end

--- Stops the engine of another environment.
function M.stop(env)
  vim.system({ program, 'stop' }, { env = env }):wait()
end

--- Everything lives in a folder with a short name, because the path of a socket has a limit.
function M.set_up(root)
  M.root = root
  program = root .. '/target/debug/examples/person'
  M.program = program
  M.folder = assert(vim.uv.fs_mkdtemp('/tmp/qtXXXXXX'))
  for _, name in ipairs({ 's', 'c', 'files' }) do
    vim.fn.mkdir(M.folder .. '/' .. name, 'p', tonumber('700', 8))
  end
  environment = {
    QUERENT_STATE_DIR = M.folder .. '/s',
    QUERENT_CONFIG_DIR = M.folder .. '/c',
    QUERENT_SSH_KEY = M.folder .. '/key',
    QUERENT_DEMO = 'test',
    XDG_CONFIG_HOME = M.folder .. '/x',
    XDG_STATE_HOME = M.folder .. '/x',
    XDG_DATA_HOME = M.folder .. '/x',
    XDG_CACHE_HOME = M.folder .. '/x',
    -- Nothing of the user's for `ssh`.
    SSH_AUTH_SOCK = '',
    SSH_ASKPASS = '',
  }
  sh({ 'ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-C', 'test', '-f', M.folder .. '/key' })
  M.database = 'plugin_' .. vim.fn.sha256(M.folder .. vim.uv.hrtime()):sub(1, 12)
  M.querent('run', 'test-postgres', 'create database ' .. M.database)
  M.add_connection('shop')
  M.add_connection('live', 'production = true')
  M.add_connection('reports', 'access = "read-only"')
  for _, statement in ipairs(vim.split(vim.trim(TABLES), ';\n?')) do
    if statement ~= '' then
      M.querent('run', 'shop', statement)
    end
  end
end

function M.tear_down()
  if not M.folder then
    return
  end
  -- First, because a Neovim that still runs starts the engine again.
  M.close_all()
  for _, env in ipairs(others) do
    M.stop(env)
  end
  if M.database then
    databases[M.database] = true
  end
  for name in pairs(databases) do
    pcall(M.querent, 'run', 'test-postgres', ('drop database if exists %s with (force)'):format(name))
  end
  pcall(M.querent, 'stop')
  vim.fn.delete(M.folder, 'rf')
  M.folder = nil
end

local homes = 0

--- An environment in which Neovim remembers nothing of the other tests.
function M.fresh_home()
  homes = homes + 1
  local home = ('%s/h%d'):format(M.folder, homes)
  vim.fn.mkdir(home, 'p')
  return { XDG_STATE_HOME = home, XDG_DATA_HOME = home }, home .. '/nvim/querent'
end

--- Writes a file and returns its path.
function M.file(name, text)
  local path = M.folder .. '/files/' .. name
  local file = assert(io.open(path, 'w'))
  file:write(text)
  file:close()
  return path
end

function M.equal(got, wanted, what)
  if not vim.deep_equal(got, wanted) then
    error(('%s: got %s, wanted %s'):format(what or 'value', vim.inspect(got), vim.inspect(wanted)), 2)
  end
end

local Editor = {}
Editor.__index = Editor

--- Starts a Neovim. Options: `file`, `width`, `height`, `env`, `before` as Lua that runs first,
--- `setup` with options of the plugin, and `keeps` for one that writes its shada file.
function M.editor(options)
  options = options or {}
  local number = #open + 1
  local socket = ('%s/n%d.%d'):format(M.folder, number, vim.uv.hrtime() % 100000)
  local setup = vim.tbl_extend('keep', options.setup or {}, { program = program })
  -- A clipboard of its own, so that nothing gets into that of the person who runs this.
  local init = M.file(
    'init' .. number .. '.lua',
    ([[
      vim.g.clipboard = {
        name = 'test',
        copy = {
          ['+'] = function(lines) _G.copied, _G.outside = table.concat(lines, '\n'), nil end,
          ['*'] = function() end,
        },
        paste = { ['+'] = function() return vim.split(_G.outside or _G.copied or '', '\n') end, ['*'] = function() return {} end },
      }
      -- The window belongs to a process of its own. This one can outlive it, and a loop without an end
      -- also keeps it from hearing a signal. So a thread ends it when the tests are gone.
      vim.fn.writefile({ tostring(vim.fn.getpid()) }, %q)
      _G.watch = vim.uv.new_thread(function(tests, own)
        while vim.uv.kill(tests, 0) == 0 do
          vim.uv.sleep(500)
        end
        vim.uv.sleep(5000)
        vim.uv.kill(own, 'sigkill')
      end, %d, vim.fn.getpid())
      -- For `Editor:command`.
      vim.api.nvim_create_autocmd('CmdlineLeave', {
        callback = function()
          vim.fn.writefile({ vim.fn.getcmdline() }, %q, 'a')
        end,
      })
      vim.opt.rtp:prepend(%q)
      vim.o.swapfile = false
      %s
      require('querent').setup(%s)
    ]]):format(socket .. '.pid', vim.fn.getpid(), socket .. '.commands', M.root, options.before or '', vim.inspect(setup))
  )
  local command = { vim.v.progpath, '--listen', socket, '-u', init }
  if not options.keeps then
    table.insert(command, 2, '--clean')
  end
  table.insert(command, options.file)
  local buffer = vim.api.nvim_create_buf(false, true)
  local self = setmetatable({ buffer = buffer, socket = socket }, Editor)
  vim.api.nvim_buf_call(buffer, function()
    self.job = vim.fn.jobstart(command, {
      term = true,
      width = options.width or 100,
      height = options.height or 30,
      env = vim.tbl_extend('force', environment, { TERM = 'xterm-256color' }, options.env or {}),
      on_exit = function()
        self.ended = true
      end,
    })
  end)
  table.insert(open, self)
  assert(vim.wait(PATIENCE, function()
    local ok, channel = pcall(vim.fn.sockconnect, 'pipe', socket, { rpc = true })
    self.channel = ok and channel or nil
    return ok
  end, 20), 'Neovim does not start')
  -- While it still asks the terminal what it can do, it loses keys.
  assert(vim.wait(PATIENCE, function()
    return vim.trim(self:screen()) ~= ''
  end, 20), 'Neovim shows nothing')
  vim.wait(250)
  return self
end

--- Runs Lua in it and returns the result.
function Editor:lua(code, ...)
  -- A Neovim that waits for a key would never answer.
  local ok = vim.wait(PATIENCE, function()
    return not vim.rpcrequest(self.channel, 'nvim_get_mode').blocking
  end, 20)
  if not ok then
    error('Neovim waits for a key', 2)
  end
  return vim.rpcrequest(self.channel, 'nvim_exec_lua', code, { ... })
end

--- Keys go through the process that draws the screen, and what a test asks goes straight to Neovim.
--- So on a busy computer the answer can come before the keys do. They always come late here, in
--- milliseconds: a test that doesn't wait for what its keys do fails every time, not now and then.
local LATE = 15

--- Sends what a terminal sends.
function Editor:sends(bytes)
  vim.defer_fn(function()
    if not self.ended then
      -- It can be about to end.
      pcall(vim.fn.chansend, self.job, bytes)
    end
  end, LATE)
end

--- Presses keys, as named in mappings.
function Editor:keys(keys)
  -- As a terminal sends them.
  keys = keys
    :gsub('<(%a+)>', { Up = '\27[A', Down = '\27[B', Right = '\27[C', Left = '\27[D', BS = '\127' })
    :gsub('<S%-Tab>', '\27[Z')
    :gsub('<S%-Down>', '\27[1;2B')
    :gsub('<S%-Up>', '\27[1;2A')
    :gsub('<F1>', '\27OP')
    :gsub('<F2>', '\27OQ')
  self:sends(vim.api.nvim_replace_termcodes(keys, true, true, true))
end

--- Types as a person does, one key after the other.
function Editor:type(keys)
  -- What a terminal sends for one key comes in one piece. Neovim waits only 50 ms for the rest.
  local marked = keys:gsub('<[%w%-]+>', '\1%0\1'):gsub('\27%[[%d;]*[%a~]', '\1%0\1')
  for part in marked:gmatch('[^\1]+') do
    local is_one = part:match('^<.+>$') or part:match('^\27%[')
    for _, key in ipairs(is_one and { part } or vim.fn.split(part, '\\zs')) do
      self:keys(key)
      vim.wait(40)
    end
  end
end

--- Presses keys one after the other, as somebody types. Each has had its effect, or waits for the
--- next one, before that comes.
function Editor:types(text)
  for char in text:gmatch('[%z\1-\127\194-\244][\128-\191]*') do
    self:keys(char == '<' and '<lt>' or char)
    vim.wait(100)
  end
end

function Editor:lines()
  return vim.api.nvim_buf_get_lines(self.buffer, 0, -1, false)
end

function Editor:screen()
  return table.concat(self:lines(), '\n')
end

--- Waits until the screen shows a text, or no longer shows it.
function Editor:sees(text, never)
  local ok = vim.wait(PATIENCE, function()
    return (self:screen():find(text, 1, true) ~= nil) == not never
  end, 20)
  if not ok then
    error(('the screen %s `%s`'):format(never and 'still shows' or 'does not show', text), 2)
  end
end

function Editor:sees_no(text)
  Editor.sees(self, text, true)
end

--- Waits until some Lua returns true.
function Editor:until_true(code, ...)
  local arguments = { ... }
  local ok = vim.wait(PATIENCE, function()
    return self:lua(code, unpack(arguments)) == true
  end, 20)
  if not ok then
    error('this does not become true: ' .. code, 2)
  end
end

--- Types an Ex command. Waits until Neovim has begun it, so what a test asks next comes after it.
function Editor:command(command)
  local function count()
    local ok, lines = pcall(vim.fn.readfile, self.socket .. '.commands')
    return ok and #lines or 0
  end
  local before = count()
  self:keys('<Esc>:' .. command .. '<CR>')
  local ok = vim.wait(PATIENCE, function()
    return count() > before
  end, 5)
  if not ok then
    error(('Neovim does not run `:%s`'):format(command), 2)
  end
end

--- What the current result says, and where it is from.
function Editor:result()
  return self:lua([[
    local tab = require('querent.buffers').current_session().current
    return tab and {
      connection = tab.connection,
      sql = tab.sql,
      kind = tab.kind,
      row = tab.chunks and tab.chunks[1] and tab.chunks[1][1],
    }
  ]])
end

--- Waits until the session has nothing to do.
function Editor:is_done()
  self:until_true([[return require('querent.buffers').current_session().order == nil]])
end

--- Waits until the engine has read the tables of the connection, which begins when a file gets one.
--- `line` and `column` count from zero and lie in the name of a table.
function Editor:knows_the_table_at(line, column)
  self:until_true(
    [[
      local client = vim.lsp.get_clients({ name = 'querent' })[1]
      local at = { uri = vim.uri_from_bufnr(0), position = { line = select(1, ...), character = select(2, ...) } }
      local found = client and client:request_sync('querent/tableAt', at, 2000, 0)
      return found ~= nil and type(found.result) == 'table' and found.result.name ~= nil
    ]],
    line,
    column
  )
end

--- Goes to the rows, and waits until the cursor is there.
function Editor:goes_to_results()
  self:keys('<C-w>j')
  self:until_true([[return vim.api.nvim_get_current_win() == require('querent.results').window()]])
end

--- Uses a button or the wheel of the mouse on a text, `more` columns behind its beginning.
function Editor:mouse(button, actions, text, more)
  for row, line in ipairs(self:lines()) do
    local at = line:find(text, 1, true)
    if at then
      local column = vim.api.nvim_strwidth(line:sub(1, at - 1)) + (more or 0)
      for _, action in ipairs(actions) do
        vim.rpcrequest(self.channel, 'nvim_input_mouse', button, action, '', 0, row - 1, column)
      end
      return
    end
  end
  error(('there is no `%s` for the mouse'):format(text), 3)
end

--- Clicks on a text, `more` columns behind its beginning.
function Editor:click(text, more, count)
  for _ = 1, count or 1 do
    self:mouse('left', { 'press', 'release' }, text, more)
  end
end

function Editor:has_ended()
  return vim.wait(PATIENCE, function()
    return self.ended == true
  end, 20)
end

--- Whether the Neovim behind the window still runs. Its number could belong to another program by now.
local function stays(editor)
  local ok, lines = pcall(vim.fn.readfile, editor.socket .. '.pid')
  local process = ok and tonumber(lines[1])
  if not process or vim.uv.kill(process, 0) ~= 0 then
    return nil
  end
  local command = vim.system({ 'ps', '-o', 'args=', '-p', tostring(process) }, { text = true }):wait().stdout or ''
  return command:find(editor.socket, 1, true) and process or nil
end

--- Takes the terminal away, as when its window is closed. Returns whether Neovim has left with it. One
--- that stays is ended.
function Editor:loses_its_terminal()
  if not self.ended then
    vim.fn.jobstop(self.job)
  end
  local has_left = vim.wait(PATIENCE, function()
    return stays(self) == nil
  end, 20)
  local process = not has_left and stays(self)
  if process then
    vim.uv.kill(process, 'sigkill')
  end
  return has_left
end

--- A question ignores what is typed before anybody can have read it.
function Editor:answers(key)
  vim.wait(400)
  self:keys(key)
end

--- What the screens show, for a test that has failed.
function M.screens()
  local texts = {}
  for index, editor in ipairs(open) do
    table.insert(texts, ('--- screen %d%s\n%s'):format(index, editor.ended and ' (ended)' or '', editor:screen()))
  end
  return table.concat(texts, '\n')
end

local names = 0

--- A Neovim with a file that has a connection. Returns the name of the file too.
function M.with(connection, text, options)
  names = names + 1
  local name = ('sql%d.sql'):format(names)
  local editor = M.editor(vim.tbl_extend('keep', options or {}, { file = M.file(name, text) }))
  editor:command('Querent connect ' .. connection)
  editor:until_true('return vim.b.querent == ...', connection)
  editor:sees(name)
  return editor, name
end

--- How many Neovims have stayed without their terminal.
M.stayed = 0

--- Ends all Neovims, but `kept`.
function M.close_all(kept)
  for _, editor in ipairs(open) do
    if editor ~= kept then
      if not editor:loses_its_terminal() then
        M.stayed = M.stayed + 1
      end
      -- Its name has the number of the process, and on a busy computer these numbers come round again.
      vim.api.nvim_buf_delete(editor.buffer, { force = true })
    end
  end
  open = { kept }
end

return M
