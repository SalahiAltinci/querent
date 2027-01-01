--- The list of connections, switching, and what a file remembers.
local world = require('world')
local equal = world.equal

--- A Neovim without any connection, for a key with a passphrase.
local function new_user(name, passphrase)
  local folder = world.folder .. '/' .. name
  vim.fn.mkdir(folder .. '/s', 'p', tonumber('700', 8))
  vim.fn.mkdir(folder .. '/c', 'p', tonumber('700', 8))
  vim.system({ 'ssh-keygen', '-q', '-t', 'ed25519', '-N', passphrase, '-C', 'test', '-f', folder .. '/key' }):wait()
  local env = {
    QUERENT_STATE_DIR = folder .. '/s',
    QUERENT_CONFIG_DIR = folder .. '/c',
    QUERENT_SSH_KEY = folder .. '/key',
    QUERENT_DEMO = '',
  }
  world.stop_later(env)
  return world.editor({ env = env }), env
end

--- Answers the questions about a new connection to the database of these tests.
local function describe_it(editor)
  for _, step in ipairs({
    { 'Database (', 'postgres' },
    { 'SSH server', '' },
    { 'Host', '127.0.0.1' },
    { 'Port', '54329' },
    { 'Name of the database', world.database },
    { 'User', 'querent' },
    { 'Password', 'querent' },
    { 'TLS', '' },
    { 'Your own access', '' },
    { 'AI agents see', '' },
    { 'Another user', '' },
    { 'Agents may ask', '' },
    { 'Production', '' },
    { 'Test it now?', 'n' },
  }) do
    editor:sees(step[1])
    editor:keys(step[2] .. '<CR>')
  end
end

return {
  {
    '`:que` is short for `:Querent`, and means nothing elsewhere',
    function()
      local editor = world.with('shop', 'select 1;\n-- que\n')
      editor:keys('/que <BS><CR>')
      editor:until_true([[return vim.fn.histget('search', -1) == 'que']])
      editor:keys(':que<CR>')
      editor:sees('shop PostgreSQL')
      editor:keys(':que keys<CR>')
      editor:until_true('return vim.fn.histget("cmd", -1) == "Querent keys"')
      editor:keys('<Esc>:echo "que x"<CR>')
      editor:until_true([[return vim.fn.histget('cmd', -1) == 'echo "que x"']])
      -- Somebody who has one of their own keeps it.
      editor:lua([[
        vim.cmd('cunabbrev que | cabbrev que echo')
        vim.g.loaded_querent = nil
        vim.cmd('silent! source ' .. vim.fn.fnameescape(...))
      ]], world.root .. '/plugin/querent.lua')
      equal(editor:lua('return vim.fn.maparg("que", "c", true)'), 'echo')
    end,
  },
  {
    'the cursor stays where somebody has gone while the connections are read again',
    function()
      local editor = world.with('shop', 'select 1;\n')
      -- Before that there are only the hints, and the cursor goes to the first one that comes.
      editor:until_true('return require("querent.connections").list ~= nil')
      editor:keys(':Querent<CR>gg')
      editor:sees('shop PostgreSQL')
      vim.wait(500)
      equal(editor:lua('return { vim.w.querent, vim.api.nvim_win_get_cursor(0)[1] }'), { 'sidebar', 1 })
      -- It begins at the first connection, not at the hints.
      editor:type('q')
      editor:command('Querent')
      editor:until_true('return vim.w.querent == "sidebar" and vim.api.nvim_win_get_cursor(0)[1] > 1')
    end,
  },
  {
    'the list shows what each connection is and what is wrong with it',
    function()
      local broken = world.folder .. '/c/connections/broken.age'
      local file = assert(io.open(broken, 'w'))
      file:write('no age file')
      file:close()
      vim.uv.fs_chmod(broken, tonumber('600', 8))
      local editor = world.editor({ width = 130 })
      editor:command('Querent')
      editor:sees('live  PRODUCTION')
      editor:sees('reports PostgreSQL read-only')
      editor:sees('broken can\'t be read')
      editor:sees('not an age file')
      vim.fn.delete(broken)
    end,
  },
  {
    'a connection opens into tables columns and keys',
    function()
      local editor = world.editor({ height = 45, width = 130 })
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:lua([[vim.fn.search('shop Post')]])
      editor:keys('<CR>')
      editor:sees('tables 2')
      editor:sees('views 1')
      editor:lua([[vim.fn.search('orders')]])
      editor:keys('<CR>')
      editor:sees('customer_id integer')
      editor:lua([[vim.fn.search('keys 2')]])
      editor:keys('<CR>')
      editor:sees('foreign key')
      editor:keys('d')
      editor:sees('REFERENCES')
      editor:keys('q')
      editor:keys('r')
      editor:sees('public.orders')
      editor:sees('120 rows')
    end,
  },
  {
    'an object is found by a part of its name',
    function()
      local editor = world.editor({ width = 130, height = 40 })
      editor:command('Querent find shop')
      editor:sees('Find in shop')
      editor:keys('twi')
      editor:sees_no('customers  table')
      editor:keys('<CR>')
      editor:sees('twice(n integer)')
      editor:until_true([[return vim.api.nvim_get_current_line():find('twice') ~= nil]])
    end,
  },
  {
    'files have different connections and remember them after a restart',
    function()
      local one = world.file('one.sql', 'select current_database();\n')
      local two = world.file('two.sql', 'select 2;\n')
      local editor = world.editor({ file = one })
      editor:command('Querent connect shop')
      editor:sees('one.sql shop')
      editor:command('edit ' .. two)
      -- Without a connection there is no bar, and running asks for one.
      editor:sees_no('one.sql shop')
      editor:command('Querent run')
      editor:sees('Connection for two.sql')
      editor:keys('live')
      editor:sees_no('reports')
      editor:keys('<CR>')
      editor:sees('PRODUCTION live')
      editor:sees('1 row')
      editor:command('qa')
      assert(editor:has_ended())
      equal(io.open(one):read('*a'), 'select current_database();\n')
      local again = world.editor({ file = two })
      again:sees('PRODUCTION live')
      again:command('edit ' .. one)
      again:sees(' shop ')
      again:keys('<CR>')
      again:sees(world.database)
    end,
  },
  {
    'the picker marks the current connection and switches to another',
    function()
      local editor = world.editor({ file = world.file('switch.sql', 'select 1;\n') })
      editor:command('Querent connect shop')
      editor:sees('switch.sql shop')
      editor:keys('gs')
      editor:sees('● shop')
      editor:keys('repo')
      editor:sees_no('● shop')
      editor:keys('<CR>')
      editor:sees(' reports  read-only ')
    end,
  },
  {
    'a console keeps its text without being saved',
    function()
      local editor = world.editor()
      editor:command('Querent console shop')
      editor:sees('console shop')
      editor:keys('iselect 42 as answer<Esc>')
      editor:sees('select 42')
      editor:command('qa')
      assert(editor:has_ended())
      local again = world.editor()
      again:command('Querent console shop')
      again:sees('select 42 as answer')
      again:sees('console shop')
      again:keys('<CR>')
      again:sees('1 row')
      equal(
        again:lua([[return vim.fn.getfperm(vim.api.nvim_buf_get_name(0))]]),
        'rw-------'
      )
    end,
  },
  {
    'renaming a connection renames its console and what files remember',
    function()
      world.add_connection('before')
      local file = world.file('renamed.sql', 'select 1;\n')
      local editor = world.editor({ file = file })
      editor:command('Querent connect before')
      editor:sees('renamed.sql before')
      editor:command('Querent console before')
      editor:sees('console before')
      editor:keys('iselect 7 as seven<Esc>')
      editor:sees('select 7')
      editor:command('Querent rename before after')
      editor:sees('console after')
      editor:keys('H')
      editor:sees('renamed.sql after')
      editor:command('qa')
      assert(editor:has_ended())
      local again = world.editor({ file = file })
      again:sees('renamed.sql after')
      again:command('Querent console after')
      again:sees('select 7 as seven')
      world.querent('connection', 'remove', 'after', '--yes')
    end,
  },
  {
    'a new user adds a connection and opens a key with a passphrase',
    function()
      local editor = new_user('new', 'some words')
      editor:command('Querent')
      editor:sees('No connections yet')
      editor:keys('<CR>')
      editor:sees('Name of the new connection')
      editor:keys('first<CR>')
      describe_it(editor)
      editor:sees('Added `first`')
      editor:sees('Enter closes this')
      editor:keys('<CR>')
      editor:sees('first locked')
      editor:keys('<CR>')
      editor:sees('Passphrase')
      editor:keys('some words<CR>')
      editor:sees('tables 2')
      equal(editor:screen():find('some words', 1, true), nil)
    end,
  },
  {
    'no letter of a passphrase becomes a command',
    function()
      local editor, env = new_user('lock', 'my:dummy words')
      editor:command('Querent add first')
      describe_it(editor)
      editor:sees('Enter closes this')
      editor:keys('<CR>')
      editor:command('edit ' .. world.file('lock.sql', ''))
      editor:command('Querent connect first')
      editor:sees('Passphrase')
      editor:keys('my:dummy words<CR>')
      editor:sees_no('Passphrase')
      editor:sees_no('first  locked')
      editor:lua([[
        table.insert(require('querent.client').when_gone, function()
          _G.is_gone = true
        end)
      ]])
      --- Until this Neovim knows it. A statement that is on its way at that moment ends with an error.
      local function stop_the_engine()
        editor:lua('_G.is_gone = false')
        world.stop(env)
        editor:until_true('return _G.is_gone')
      end
      local function nothing_is_known()
        editor:lua([[
          for number = 1, vim.fn.histnr('cmd') do
            assert(not vim.fn.histget('cmd', number):find('dummy'), 'it is in the history of commands')
          end
        ]])
      end
      -- What the wheel does when there is more than the window shows.
      editor:lua([[
        require('querent.async').go(function()
          local command = { 'sh', '-c', 'seq 30; for i in 1 2; do read -r line; echo "got $line"; done; read -r line' }
          require('querent.terminal').run(command, { title = 'Try', asks = true, close = true, height = 10 })
        end)
      ]])
      editor:sees('30')
      for turn, before in ipairs({ '', '<C-w>' }) do
        editor:sees('-- TERMINAL --')
        editor:mouse('wheel', { 'up' }, '25')
        editor:sees_no('-- TERMINAL --')
        editor:keys(before .. ':dummy €' .. turn .. '<CR>')
        editor:sees('got :dummy €' .. turn)
      end
      editor:keys('<CR>')
      editor:sees_no(' Try ')
      nothing_is_known()
      -- While typing, where the window used to open without the terminal mode.
      stop_the_engine()
      editor:keys('iselect 41 + 1 as answer;')
      editor:sees('first  locked')
      editor:sees_no('Passphrase')
      -- A key that comes at once after others is part of a pasted text.
      vim.wait(200)
      editor:keys('<C-j>')
      editor:sees('Passphrase')
      editor:sees('-- TERMINAL --')
      editor:keys('my:dummy words<CR>')
      editor:sees('row 1 · answer')
      editor:sees('-- INSERT --')
      nothing_is_known()
      editor:keys('<Esc>')
      local function leave()
        editor:keys('<C-\\><C-n>')
        editor:sees_no('-- TERMINAL --')
      end
      for _, leaves in ipairs({
        function()
          editor:click('Passphrase')
        end,
        function()
          editor:mouse('wheel', { 'up' }, 'Passphrase')
        end,
        -- The text, the rows of the statement before, and the line of the messages.
        function()
          editor:click('select 41')
          editor:click('answer ')
          editor:click('-- TERMINAL --')
        end,
        function()
          editor:mouse('right', { 'press', 'release' }, 'select 41')
          editor:mouse('right', { 'press', 'release' }, 'Passphrase')
          editor:mouse('middle', { 'press', 'release' }, 'select 41')
        end,
        leave,
        function()
          leave()
          editor:click('select 41')
          editor:mouse('right', { 'press', 'release' }, 'Passphrase')
        end,
        function()
          leave()
          -- The help, and the text that was in the window before.
          editor:keys('<F1>')
          editor:sees('-- TERMINAL --')
          leave()
          editor:keys('<C-o>')
          editor:sees('-- TERMINAL --')
        end,
        function()
          editor:keys('<C-\\><C-n><C-w>p')
          editor:sees_no('-- TERMINAL --')
          editor:keys('<C-w>p')
          editor:sees('-- TERMINAL --')
        end,
      }) do
        editor:is_done()
        stop_the_engine()
        editor:keys('<CR>')
        editor:sees('Passphrase')
        editor:sees('-- TERMINAL --')
        leaves()
        vim.wait(200)
        equal(editor:lua('return vim.bo.buftype'), 'terminal')
        editor:keys('my:dummy words<CR>')
        editor:sees_no('Passphrase')
        editor:sees('row 1 · answer')
        equal(editor:lua('return vim.fn.getline(1)'), 'select 41 + 1 as answer;')
        nothing_is_known()
      end
      -- Without looking, somebody tries it once more than it asks. The time stands still, so that
      -- a busy computer can't make a pause between the letters.
      editor:is_done()
      stop_the_engine()
      editor:lua([[
        _G.hrtime = vim.uv.hrtime
        local now = vim.uv.hrtime()
        vim.uv.hrtime = function()
          return now
        end
      ]])
      editor:keys('<CR>')
      for attempt = 1, 3 do
        editor:until_true(
          [[
            local text = table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\n')
            return select(2, text:gsub('Passphrase', '')) == ...
          ]],
          attempt
        )
        editor:keys('qmy:dummy word<CR>')
      end
      editor:sees('Enter closes this')
      editor:lua([[
        vim.keymap.set('n', '<F2>', function()
          _G.has_come = true
        end)
      ]])
      editor:keys('qmy:dummy words<CR><F2>')
      editor:until_true('return _G.has_come')
      editor:sees('Enter closes this')
      nothing_is_known()
      -- After a pause, the keys do again what they do in every window.
      editor:lua('vim.uv.hrtime = _G.hrtime')
      vim.wait(1100)
      editor:keys('<CR>')
      editor:sees('the SSH key is still locked')
      equal(editor:lua('return vim.fn.getline(1)'), 'select 41 + 1 as answer;')
    end,
  },
  {
    'without the program it says how to get it',
    function()
      local editor = world.editor({ width = 130, before = [[vim.env.PATH = '/usr/bin:/bin']], setup = { program = '/nowhere/querent' } })
      editor:command('Querent')
      editor:sees('which is not a')
      editor:command('checkhealth querent')
      editor:sees('/nowhere/querent')
    end,
  },
  {
    'a new SSH server is met in a terminal window and then the statement runs',
    function()
      -- `ssh` reads nothing but the folder `ssh` in the config folder, see `person.rs`.
      local folder = world.folder .. '/c/ssh'
      vim.fn.mkdir(folder, 'p', tonumber('700', 8))
      world.file('known_hosts', '')
      vim.uv.fs_copyfile(world.folder .. '/files/known_hosts', folder .. '/known_hosts')
      world.add_connection(
        'behind',
        '[ssh]\nhost = "127.0.0.1"\nport = 22229\nuser = "typed"',
        { host = 'localhost', port = 5432 }
      )
      local editor = world.with('behind', 'select 8 as eight;\n', { width = 130 })
      editor:command('Querent')
      editor:sees('behind via 127.0.0.1 PostgreSQL')
      editor:keys('<C-w>l')
      editor:keys('<CR>')
      editor:sees('isn\'t known yet')
      editor:answers('n')
      editor:sees('failed')
      -- It is about the way to the database, so nothing in the text is wrong.
      equal(editor:lua('return #vim.diagnostic.get(0)'), 0)
      equal(editor:lines()[2]:find('failed', 1, true), nil)
      editor:keys('<CR>')
      editor:sees('Sign in at the SSH server')
      editor:answers('s')
      editor:sees('(yes/no')
      editor:keys('yes<CR>')
      editor:sees('password: ')
      editor:keys('querent<CR>')
      editor:sees('row 1 · eight')
      world.querent('connection', 'remove', 'behind', '--yes')
    end,
  },
  {
    'other databases have a tree and first rows too',
    function()
      local file = world.file('small.db', '')
      world.add_lines('small', { 'kind = "sqlite"', ('database = "%s"'):format(file) })
      world.querent('run', 'small', 'create table fruit (id integer primary key, name text)')
      world.querent('run', 'small', 'insert into fruit values (1, \'apple\')')
      world.add_lines('cache', {
        'kind = "redis"',
        'host = "127.0.0.1"',
        'port = 63799',
        'database = "13"',
        'password = "querent"',
      })
      local prefix = world.database
      world.querent('run', 'cache', ('set %s:one 1'):format(prefix))
      local editor = world.editor({ width = 150, height = 45 })
      editor:command('Querent')
      editor:sees('small SQLite')
      editor:lua([[vim.fn.search('small SQLite')]])
      editor:keys('l')
      editor:sees('fruit')
      editor:lua([[vim.fn.search('fruit')]])
      editor:keys('r')
      editor:sees(' 1 │ apple')
      editor:lua([[vim.fn.search('cache Redis')]])
      editor:keys('l')
      editor:sees('groups of keys')
      editor:lua([[vim.fn.search(...)]], prefix)
      editor:keys('r')
      editor:sees(prefix .. ':one')
      world.querent('run', 'cache', ('del %s:one'):format(prefix))
      world.querent('connection', 'remove', 'cache', '--yes')
      world.querent('connection', 'remove', 'small', '--yes')
    end,
  },
  {
    'a question about a new SSH server comes once for all who wait for it',
    function()
      local folder = world.folder .. '/c/ssh'
      vim.fn.mkdir(folder, 'p', tonumber('700', 8))
      world.file('known_hosts', '')
      vim.uv.fs_copyfile(world.folder .. '/files/known_hosts', folder .. '/known_hosts')
      -- Another port than in the test above, so that no tunnel is there already.
      world.add_connection(
        'gate',
        '[ssh]\nhost = "localhost"\nport = 22229\nuser = "typed"',
        { host = 'localhost', port = 5432 }
      )
      local editor = world.with('gate', 'select 8 as eight;\n', { width = 130, height = 40 })
      editor:command('Querent')
      editor:sees('gate via localhost')
      editor:lua([[
        -- As many as there can be at once: the tree, two windows, and a statement.
        local client, async = require('querent.client'), require('querent.async')
        _G.done = {}
        for index = 1, 3 do
          async.go(function()
            local answer, err = client.request('querent/outline', { connection = 'gate' })
            _G.done[index] = answer and 'worked' or err.message
          end)
        end
        vim.fn.search('gate via')
      ]])
      editor:keys('<CR>')
      editor:sees('Sign in at the SSH server')
      editor:answers('s')
      editor:sees('(yes/no')
      editor:keys('yes<CR>')
      editor:sees('password: ')
      -- What ssh says about it stands above its question, and the cursor behind that.
      editor:sees('ssh: Warning: Permanently added')
      local warning, question
      for index, line in ipairs(editor:lines()) do
        warning = line:find('Permanently added', 1, true) and index or warning
        question = line:find("'s password:", 1, true) and index or question
      end
      assert(warning < question, 'the warning is below the question')
      equal(editor:lua([[
        local cursor = vim.api.nvim_win_get_cursor(0)
        return vim.api.nvim_get_current_line():sub(1, cursor[2]):find('password: ?$') ~= nil
      ]]), true)
      editor:keys('querent<CR>')
      editor:until_true('return #_G.done == 3')
      equal(editor:lua('return _G.done'), { 'worked', 'worked', 'worked' })
      editor:sees('tables 2')
      vim.wait(500)
      equal(editor:screen():find('Sign in at', 1, true), nil)
      world.querent('connection', 'remove', 'gate', '--yes')
    end,
  },
}
