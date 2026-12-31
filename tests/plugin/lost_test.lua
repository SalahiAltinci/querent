--- Transactions and sessions that end without the user, and secrets.
local world = require('world')
local equal = world.equal

return {
  {
    'the end of the engine says that the changes are undone',
    function()
      world.fill()
      local editor = world.with('shop', 'begin;\ndelete from t where id > 0;\ncommit;\n', { width = 130 })
      editor:keys('Vj<CR>')
      editor:sees('transaction open')
      editor:is_done()
      world.querent('stop')
      editor:sees('the engine has ended. The open transaction is undone')
      editor:sees('transaction lost')
      editor:sees('The transaction was lost with its connection. The database has undone its changes.')
      editor:sees('and undone again')
      -- A commit that would commit nothing must not look like one.
      editor:keys('<Esc>3G<CR>')
      editor:sees('the transaction was lost, its changes are undone')
      editor:sees_no('transaction lost')
      equal(world.count(), 10)
    end,
  },
  {
    'a change after a lost transaction asks first',
    function()
      world.fill()
      local editor = world.with('shop', 'begin;\ndelete from t where id = 1;\nselect 1;\n')
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:is_done()
      world.disconnect_all()
      editor:keys('3G<CR>')
      editor:sees('The open transaction is lost')
      editor:keys('2G<CR>')
      editor:sees('What runs now is kept at once')
      editor:answers('<CR>')
      equal(world.count(), 10)
      editor:keys('2G<CR>')
      editor:sees('What runs now is kept at once')
      editor:answers('y')
      editor:sees('1 row changed')
      equal(world.count(), 9)
    end,
  },
  {
    'a write that loses its connection is not sent again',
    function()
      world.fill()
      local editor = world.with('shop', 'insert into t values (11);\nselect count(*) from t;\n')
      editor:keys('<CR>')
      editor:sees('1 row changed')
      editor:is_done()
      world.disconnect_all()
      editor:keys('<CR>')
      editor:sees('failed')
      editor:is_done()
      equal(world.count(), 11)
      -- A read is, and says so.
      editor:keys('2G<CR>')
      editor:sees('connected again, in a new session')
    end,
  },
  {
    'an error in a new session says that it is new',
    function()
      world.querent('run', 'shop', 'create schema if not exists apart')
      world.querent('run', 'shop', 'create table if not exists apart.invoices (id int)')
      local editor = world.with('shop', 'set search_path = apart;\nselect * from invoices;\n')
      editor:keys('g<CR>')
      editor:sees('0 rows')
      editor:is_done()
      world.disconnect_all()
      editor:keys('2G<CR>')
      editor:sees('relation "invoices" does not exist')
      editor:sees('connected again, in a new session')
    end,
  },
  {
    'a deleted buffer without a name asks about its transaction',
    function()
      world.fill()
      local editor = world.editor()
      editor:command('Querent connect shop')
      editor:sees('no name shop')
      editor:keys('ibegin; delete from t where id = 1;<Esc>g<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('bdelete!')
      editor:sees('has an open transaction on shop')
      editor:answers('<CR>')
      editor:sees('stays open, without a file')
      editor:command('qa')
      editor:sees('Leave Neovim')
      editor:answers('c')
      assert(editor:has_ended())
      equal(world.count(), 9)
    end,
  },
  {
    'renaming a connection asks about a transaction that was left behind',
    function()
      world.fill()
      world.add_connection('old1')
      local editor, name = world.with('old1', 'begin;\ndelete from t where id = 1;\n')
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('bdelete')
      editor:sees('still has an open transaction')
      editor:command('Querent rename old1 new1')
      editor:sees('has an open transaction on old1')
      editor:answers('c')
      editor:until_true([[
        for _, connection in ipairs(require('querent.connections').list or {}) do
          if connection.name == 'new1' then return true end
        end
      ]])
      equal(world.count(), 9)
      editor:command('edit ' .. world.folder .. '/files/' .. name)
      editor:sees('sql new1')
    end,
  },
  {
    'no password gets into a register or a file',
    function()
      local folder = world.folder .. '/k'
      for _, name in ipairs({ 's', 'c', 'x' }) do
        vim.fn.mkdir(folder .. '/' .. name, 'p', tonumber('700', 8))
      end
      vim.system({ 'ssh-keygen', '-q', '-t', 'ed25519', '-N', 'secret42', '-C', 'test', '-f', folder .. '/key' }):wait()
      local env = {
        QUERENT_STATE_DIR = folder .. '/s',
        QUERENT_CONFIG_DIR = folder .. '/c',
        QUERENT_SSH_KEY = folder .. '/key',
        QUERENT_DEMO = '',
      }
      for _, name in ipairs({ 'CONFIG', 'STATE', 'DATA', 'CACHE' }) do
        env['XDG_' .. name .. '_HOME'] = folder .. '/x'
      end
      world.stop_later(env)
      local editor = world.editor({ env = env, keeps = true })
      editor:keys('qq')
      editor:sees('recording @q')
      editor:command('Querent unlock')
      editor:sees('Passphrase')
      editor:sees('Open the SSH key')
      -- Nor can one begin here.
      editor:keys('<C-\\><C-n>')
      editor:sees_no('-- TERMINAL --')
      editor:keys('qwi')
      editor:sees('-- TERMINAL --')
      editor:keys('secret42<CR>')
      editor:sees_no('Passphrase')
      equal(editor:lua([[return { vim.fn.reg_recording(), vim.fn.getreg('q'), vim.fn.getreg('w') }]]), { '', '', '' })
      -- The one that the user believes to need for the end of theirs.
      editor:keys('q')
      editor:sees('the recording has ended already')
      editor:keys('qa')
      editor:sees('recording @a')
      editor:command('Querent add hidden')
      for _, step in ipairs({
        { 'Database (', 'postgres' },
        { 'SSH server', '' },
        { 'Host', '127.0.0.1' },
        { 'Port', '54329' },
        { 'Name of the database', 'querent' },
        { 'User', 'querent' },
        { 'Password', 'secret77' },
        { 'TLS', '' },
        { 'Your own access', '' },
        { 'AI agents see', '' },
        { 'Another user', '' },
        { 'Production', '' },
      }) do
        editor:sees(step[1])
        editor:keys(step[2] .. '<CR>')
      end
      editor:sees('Enter closes this')
      editor:keys('<CR>')
      editor:command('qa')
      assert(editor:has_ended())
      local shada = vim.fn.glob(folder .. '/x/nvim/shada/*.shada', true, true)
      equal(#shada, 1)
      local found = vim.system({ 'grep', '-rlaE', 'secret42|secret77', folder }, { text = true }):wait()
      equal(found.stdout, '')
    end,
  },
  {
    'a second q after hiding a window records nothing',
    function()
      local editor = world.with('shop', 'select 1;\n')
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:keys('<C-w>j')
      editor:keys('qqa')
      vim.wait(200)
      equal(editor:lua('return vim.fn.reg_recording()'), '')
      editor:keys('<Esc>')
      vim.wait(700)
      editor:keys('qa')
      editor:sees('recording @a')
    end,
  },
  {
    'a macro to which somebody adds keeps what it had',
    function()
      local editor = world.editor()
      editor:lua([[vim.fn.setreg('q', 'ihello', 'c')]])
      editor:keys('qQ')
      editor:sees('recording @Q')
      editor:command('Querent test shop')
      editor:sees('Your recording into Q has ended')
      equal(editor:lua([[return vim.fn.getreg('q')]]), 'ihello')
    end,
  },
  {
    'nobody claims that changes are undone when the connection ends during a commit',
    function()
      world.fill()
      world.querent('run', 'shop', 'create function slow_end() returns trigger language plpgsql as $$ begin perform pg_sleep(30); return null; end $$')
      world.querent(
        'run',
        'shop',
        'create constraint trigger slow_end after delete on t deferrable initially deferred for each row execute function slow_end()'
      )
      for _, how in ipairs({ 'key', 'command', 'engine' }) do
        local editor = world.with('shop', 'begin;\ndelete from t where id = 1;\ncommit;\n')
        editor:keys('Vj<CR>')
        editor:sees('1 row changed')
        editor:is_done()
        editor:keys('<Esc>')
        if how == 'command' then
          editor:command('Querent commit')
        else
          editor:keys('3G<CR>')
        end
        editor:sees('running')
        vim.wait(300)
        if how == 'engine' then
          world.kill_engine()
          editor:sees('Look whether the last commit has worked')
        else
          world.disconnect_all()
          editor:sees(how == 'key' and 'Nobody knows whether the changes' or 'took effect is unknown')
        end
        if how == 'command' then
          -- Below the result of the `delete`, which stays on the screen.
          editor:sees('The connection ended during a commit')
        end
        editor:sees('transaction lost')
        equal(editor:screen():find('undone', 1, true), nil, how)
        editor:keys('2G<CR>')
        editor:sees('look first whether the changes are there')
        editor:answers('n')
        editor:command('Querent commit')
        editor:sees('Look whether it has worked')
        equal(editor:screen():find('undone', 1, true), nil, how)
        world.close_all()
        world.disconnect_all()
      end
    end,
  },
  {
    'a statement ends when the engine dies under it and the next one runs',
    function()
      local editor = world.with('shop', 'select pg_sleep(20);\nselect 5 as five;\n')
      editor:keys('<CR>')
      editor:sees('running')
      world.kill_engine()
      editor:sees('the engine has ended')
      editor:is_done()
      editor:sees_no('running')
      editor:keys('2G<CR>')
      editor:sees('row 1 · five')
    end,
  },
  {
    'esc and the arrows reach the program in the terminal window',
    function()
      local editor = world.editor({
        before = [[
          vim.keymap.set('t', '<Esc>', '<C-\\><C-n>')
          vim.keymap.set('t', '<Esc><Esc>', '<C-\\><C-n>')
          vim.keymap.set('t', '<Up>', '<C-\\><C-n>')
        ]],
      })
      editor:lua([[
        require('querent.async').go(function()
          -- Shows what it gets, letter by letter, and ends after five.
          _G.worked = require('querent.terminal').run(
            { 'sh', '-c', 'stty raw -echo; echo ready; dd bs=1 count=5 2>/dev/null | od -An -tx1' },
            { title = 'Keys' }
          )
          _G.ended = true
        end)
      ]])
      editor:sees('ready')
      editor:keys('<Esc>')
      vim.wait(100)
      equal(editor:lua('return vim.api.nvim_get_mode().mode'), 't')
      editor:keys('<Up>q')
      editor:sees('1b  1b  5b  41  71')
      editor:sees('Enter closes this')
      -- Only now it closes the window.
      editor:keys('<Esc>')
      editor:until_true('return _G.ended')
      equal(editor:lua('return _G.worked'), true)
    end,
  },
}
