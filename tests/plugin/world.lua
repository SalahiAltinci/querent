--- What the tests of the plugin share: folders, an engine, a database, and Neovims to drive.
local M = {}

--- Checks in here wait this long for the screen to show something.
local PATIENCE = 15000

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

function M.add_connection(name, more)
  local lines = {
    'kind = "postgres"',
    'host = "127.0.0.1"',
    'port = 54329',
    ('database = "%s"'):format(M.database),
    'user = "querent"',
    'password = "querent"',
    more or '',
  }
  sh({ program, 'connection', 'add', name, '--stdin' }, table.concat(lines, '\n'))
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
  -- First, because a Neovim that still runs starts the engine again.
  M.close_all()
  for _, env in ipairs(others) do
    vim.system({ program, 'stop' }, { env = env }):wait()
  end
  if M.database then
    pcall(M.querent, 'run', 'test-postgres', ('drop database if exists %s with (force)'):format(M.database))
  end
  pcall(M.querent, 'stop')
  vim.fn.delete(M.folder, 'rf')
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

--- Starts a Neovim. Options: `file`, `width`, `height`, `env`, `before` as Lua that runs first, `setup` with
--- options of the plugin.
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
          ['+'] = function(lines) _G.copied = table.concat(lines, '\n') end,
          ['*'] = function() end,
        },
        paste = { ['+'] = function() return {} end, ['*'] = function() return {} end },
      }
      vim.opt.rtp:prepend(%q)
      vim.o.swapfile = false
      %s
      require('querent').setup(%s)
    ]]):format(M.root, options.before or '', vim.inspect(setup))
  )
  local command = { vim.v.progpath, '--clean', '--listen', socket, '-u', init }
  table.insert(command, options.file)
  local buffer = vim.api.nvim_create_buf(false, true)
  local self = setmetatable({ buffer = buffer }, Editor)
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
  -- While it still asks the terminal what it can do, it loses an Escape.
  vim.wait(250)
  return self
end

--- Runs Lua in it and returns the result.
function Editor:lua(code, ...)
  return vim.rpcrequest(self.channel, 'nvim_exec_lua', code, { ... })
end

--- Presses keys, as named in mappings.
function Editor:keys(keys)
  vim.fn.chansend(self.job, vim.api.nvim_replace_termcodes(keys, true, true, true))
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

--- Runs an Ex command. Waits until the screen is ready for it.
function Editor:command(command)
  self:keys('<Esc>:' .. command .. '<CR>')
end

function Editor:has_ended()
  return vim.wait(PATIENCE, function()
    return self.ended == true
  end, 20)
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

function M.close_all()
  for _, editor in ipairs(open) do
    if not editor.ended then
      vim.fn.jobstop(editor.job)
      vim.wait(5000, function()
        return editor.ended == true
      end, 10)
    end
  end
  open = {}
end

return M
