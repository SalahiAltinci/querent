--- The windows next to other windows, files, sessions and settings of the user.
local world = require('world')
local equal = world.equal

return {
  {
    'the windows work after a session of Neovim was loaded',
    function()
      local editor = world.with('shop', 'select 7 as seven;\n')
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      local session = world.folder .. '/files/Session.vim'
      editor:command('mksession! ' .. session)
      editor:until_true('return vim.fn.filereadable(...) == 1', session)
      world.close_all()
      local again = world.editor()
      again:command('source ' .. session)
      again:sees('sql shop')
      again:until_true('return #vim.api.nvim_list_wins() == 1')
      again:keys('<CR>')
      again:sees(' seven')
      again:command('Querent')
      again:sees('shop PostgreSQL')
      equal(again:lua([[return vim.fn.execute('messages'):find('E95') == nil]]), true)
    end,
  },
  {
    'quit closes a tab and leaves with the last one',
    function()
      local editor = world.with('shop', 'select 1;\n')
      local two = world.file('second.sql', 'select 2;\n')
      editor:command('edit ' .. two)
      editor:command('Querent connect live')
      editor:sees('second.sql !live')
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:keys('<C-w>l')
      local windows = editor:lua('return #vim.api.nvim_tabpage_list_wins(0)')
      editor:command('q')
      editor:sees_no('second.sql')
      editor:sees(' shop ')
      equal(editor:lua('return #vim.api.nvim_tabpage_list_wins(0)'), windows)
      editor:command('q')
      assert(editor:has_ended())
    end,
  },
  {
    'quitall leaves with several tabs and an option keeps the usual quit',
    function()
      for _, how in ipairs({ { 'qa' }, { 'q', { quit_closes_tab = false } } }) do
        local editor = world.with('shop', 'select 1;\n', { setup = how[2] })
        editor:command('edit ' .. world.file('third.sql', 'select 3;\n'))
        editor:command('Querent connect shop')
        editor:sees('third.sql shop')
        editor:command(how[1])
        assert(editor:has_ended())
        world.close_all()
      end
    end,
  },
  {
    'a file that is opened in the list or the results goes to the window for files',
    function()
      local editor = world.with('shop', 'select 1;\n', { width = 120 })
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      for number, keys in ipairs({ '', '<C-w>b' }) do
        editor:keys(keys)
        local name = ('opened%d.txt'):format(number)
        editor:command('edit ' .. world.file(name, 'text of a file\n'))
        editor:until_true('return vim.fn.expand("%:t") == ... and vim.w.querent == nil', name)
        editor:sees('shop PostgreSQL')
        editor:sees('?column?')
        editor:sees('text of a file')
        equal(editor:lua('return #vim.api.nvim_tabpage_list_wins(0)'), 3)
      end
    end,
  },
  {
    'rows of another file are not shown below a new one',
    function()
      local editor = world.with('shop', 'select 5 as five;\n')
      editor:keys('<CR>')
      editor:sees(' five ')
      editor:command('edit ' .. world.file('fresh.sql', 'select 1;\n'))
      editor:command('Querent connect live')
      editor:sees('PRODUCTION live')
      editor:sees('Nothing has run in this file yet')
      editor:sees_no(' five ')
      editor:keys('H')
      editor:sees(' five ')
    end,
  },
  {
    'K says what to press where there is no row',
    function()
      local editor = world.with('shop', 'select 5 as five;\n')
      editor:keys('<CR>')
      editor:sees(' five ')
      editor:command('edit ' .. world.file('unused.sql', 'select 1;\n'))
      editor:command('Querent connect shop')
      editor:sees('Nothing has run in this file yet')
      editor:goes_to_results()
      editor:type('K')
      editor:sees('nothing has run in this file yet, so there is no row here')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:until_true("return vim.bo.filetype == 'querent-sidebar'")
      editor:type('K')
      editor:sees('here Enter opens this, d shows its SQL, g? shows all keys')
      equal(editor:lua("return vim.fn.execute('messages'):find('manual entry') == nil"), true)
    end,
  },
  {
    'a file with SQL and no connection says how to get one',
    function()
      local editor = world.editor({ file = world.file('bare.sql', 'select 1;\n'), before = 'vim.o.mouse = "a"' })
      editor:sees('no connection, gs chooses one')
      editor:keys('gs')
      editor:sees('Connection for bare.sql')
      editor:keys('<Esc>')
      editor:sees_no('Connection for')
      editor:click('no connection')
      editor:sees('Connection for bare.sql')
      editor:keys('shop<CR>')
      editor:sees('bare.sql shop')
      world.close_all()
      local quiet = world.editor({ file = world.file('bare2.sql', 'select 1;\n'), setup = { hints = false } })
      quiet:sees('select 1')
      equal(quiet:lua('return { vim.wo.winbar, vim.fn.maparg("gs", "n") }'), { '', '' })
    end,
  },
  {
    'the cursor stays on its statement when another connection was chosen or not',
    function()
      local editor = world.with('shop', 'select 1 as one; select 2 as two; select 3 as three;\n')
      local function column()
        return editor:lua([[return vim.api.nvim_get_mode().mode .. vim.api.nvim_win_get_cursor(0)[2] ]])
      end
      editor:keys('17|l')
      editor:until_true([[return vim.api.nvim_win_get_cursor(0)[2] == 17]])
      -- At both ends of a line, and next to a letter of two bytes.
      local other = world.with('shop', "select 'äöü';\n")
      for _, place in ipairs({ '0', '$', '9|', '10|' }) do
        local at = other:lua([[
          vim.cmd.normal({ ..., bang = true })
          return vim.api.nvim_win_get_cursor(0)[2]
        ]], place)
        other:keys('gs')
        other:sees('Connection for')
        other:keys('<Esc>')
        other:sees_no('Connection for')
        other:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
        equal(other:lua([[return vim.api.nvim_win_get_cursor(0)[2] ]]), at, place)
      end
      for _, key in ipairs({ '<Esc>', '<C-c>', '<Esc>', '<CR>' }) do
        editor:keys('gs')
        editor:sees('Connection for')
        editor:keys(key)
        editor:sees_no('Connection for')
        editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
        equal(column(), 'n17', key)
      end
      -- Also when the next key is there before the list has closed. Esc and a letter at once would be
      -- one key for a terminal.
      for _, key in ipairs({ '<C-c>', '<CR>' }) do
        world.close_all()
        editor = world.with('shop', 'select 1 as one; select 2 as two; select 3 as three;\nselect 4 as four;\n')
        editor:keys('17|l')
        for _, behind in ipairs({ 'jk', 'j', '<CR>' }) do
          editor:keys('gs')
          editor:sees('Connection for')
          -- The names have come.
          editor:sees('live')
          editor:keys(key .. behind)
          editor:sees_no('Connection for')
          if behind == 'j' then
            editor:until_true([[return vim.api.nvim_win_get_cursor(0)[1] == 2]])
            editor:keys('k')
          end
        end
        editor:until_true([[
          local session = require('querent.buffers').current_session()
          return session and session.current and session.current.sql ~= nil and not session.order
        ]])
        equal(editor:lua([[return require('querent.buffers').current_session().current.sql]]), 'select 2 as two', key)
        equal(column(), 'n17', key)
      end
    end,
  },
  {
    'a file of another type remembers its connection',
    function()
      local notes = world.file('notes.txt', 'select 6 as six;\n')
      local editor = world.editor({ file = notes })
      editor:command('Querent connect shop')
      editor:sees('notes.txt shop')
      editor:command('qa')
      assert(editor:has_ended())
      local again = world.editor({ file = notes })
      again:sees('notes.txt shop')
      again:keys('<CR>')
      again:sees(' six')
    end,
  },
  {
    'a console goes to the console of the other connection',
    function()
      local editor = world.editor()
      editor:command('Querent console shop')
      editor:sees('console shop')
      editor:sees('i to write, Esc, then Enter runs it')
      editor:keys('iselect 1;<Esc>')
      editor:sees_no('i to write')
      editor:keys('gsrepo<CR>')
      editor:sees('2 console reports ×')
      editor:keys('H')
      editor:sees('1 console shop ×')
      editor:sees('select 1;')
    end,
  },
  {
    'the settings of the user stay',
    function()
      local editor = world.editor({
        file = world.file('bars.sql', 'select 1;\n'),
        before = 'vim.o.winbar = "GLOBAL" vim.o.laststatus = 3 vim.o.statusline = "MY STATUS"',
      })
      editor:sees('GLOBAL')
      editor:command('setlocal winbar=LOCAL')
      editor:sees('LOCAL')
      editor:command('Querent connect shop')
      editor:sees('bars.sql shop')
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:keys('<C-w>j')
      editor:until_true([[return vim.w.querent == 'results']])
      vim.wait(100)
      editor:sees('MY STATUS')
      editor:keys('<C-w>k')
      editor:command('Querent disconnect')
      editor:sees('LOCAL')
    end,
  },
  {
    'a name with a percent sign runs nothing in the bar',
    function()
      world.file('a%{1+1}%#Error#b.sql', 'select 1;\n')
      local editor = world.editor({ width = 120 })
      editor:lua([[vim.cmd.edit({ ..., magic = { file = false } })]], world.folder .. '/files/a%{1+1}%#Error#b.sql')
      editor:command('Querent connect shop')
      editor:sees('1 a%{1+1}%#Error#b.sql shop')
      editor:keys('Gccselect 5 as "%{2+2}%*";<Esc><CR>')
      editor:sees('1 select 5 as "%{2+2}%*"')
    end,
  },
  {
    'production is red while the key is locked when it was seen before',
    function()
      local folder = world.folder .. '/l'
      for _, name in ipairs({ 's', 'c', 'x' }) do
        vim.fn.mkdir(folder .. '/' .. name, 'p', tonumber('700', 8))
      end
      vim.system({ 'ssh-keygen', '-q', '-t', 'ed25519', '-N', 'some words', '-C', 'test', '-f', folder .. '/key' }):wait()
      local env = {
        QUERENT_STATE_DIR = folder .. '/s',
        QUERENT_CONFIG_DIR = folder .. '/c',
        QUERENT_SSH_KEY = folder .. '/key',
        QUERENT_DEMO = '',
        XDG_STATE_HOME = folder .. '/x',
      }
      world.stop_later(env)
      local function add(name, more)
        local input = ('kind = "postgres"\nhost = "127.0.0.1"\nport = 54329\ndatabase = "querent"\nuser = "querent"\npassword = "querent"\n%s'):format(more)
        vim.system({ world.program, 'connection', 'add', name, '--stdin' }, { env = env, stdin = input }):wait()
      end
      add('red', 'production = true')
      add('plain', '')
      local file = world.file('locked.sql', 'select 1;\n')
      local editor = world.editor({ env = env, file = file, width = 120 })
      editor:command('Querent')
      editor:sees('red locked, maybe production')
      editor:keys('<C-w>l')
      editor:command('Querent connect red')
      editor:sees('To open the connection red')
      editor:keys('some words<CR>')
      editor:sees('PRODUCTION red')
      world.close_all()
      vim.system({ world.program, 'stop' }, { env = env }):wait()
      add('late', '')
      local again = world.editor({ env = env, file = file, width = 150 })
      again:sees('PRODUCTION red')
      again:sees('locked')
      again:command('Querent')
      again:sees('red  PRODUCTION  PostgreSQL locked')
      again:sees('plain PostgreSQL locked')
      again:sees('late locked, maybe production')
    end,
  },
  {
    'a program that is too old is named',
    function()
      local editor = world.editor({
        width = 120,
        before = [[require('querent.client').REQUESTS = 99]],
      })
      editor:command('checkhealth querent')
      editor:sees('is older than the plugin')
      editor:command('Querent')
      editor:sees('Querent build')
    end,
  },
  {
    'an old message goes away when something runs',
    function()
      local editor = world.with('shop', '\n\n\nselect 1;\nselect pg_sleep(1);\n')
      editor:keys('5G<CR>')
      editor:sees('running')
      editor:keys('<CR>')
      editor:sees('the statement before is still running')
      editor:is_done()
      editor:keys('4G<CR>')
      editor:sees('1 row')
      editor:sees_no('is still running')
    end,
  },
  {
    'the mouse does what the hints say',
    function()
      local editor = world.with('shop', 'select detail from orders limit 1;\n', {
        width = 130,
        before = 'vim.o.mouse = "a"',
      })
      editor:sees('g? keys')
      editor:click('g? keys')
      editor:sees('Run the statement under the cursor')
      editor:keys('q')
      editor:click(' shop ', 1)
      editor:sees('Connection for')
      editor:keys('<Esc>')
      editor:sees_no('Connection for')
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:click('{"a"', 0, 2)
      editor:sees('    2.50')
      editor:keys('q')
      editor:sees_no('    2.50')
      -- The hints change once Neovim has noticed that the cursor is back.
      editor:sees('Y copy')
      editor:click('Y copy')
      editor:sees('All 1 row as CSV')
      editor:keys('<Esc>')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:lua([[vim.fn.search('shop Post')]])
      editor:keys('<CR>')
      editor:sees('▸ customers')
      editor:click('customers', 0, 2)
      editor:sees('public.customers')
      editor:sees('Grace')
      editor:click('/ find')
      editor:sees('Find in')
    end,
  },
  {
    'the list has its keys again after somebody has deleted it',
    function()
      local editor = world.with('shop', 'select 5 as five;\n')
      for _, how in ipairs({ 'bdelete', 'bunload', 'bwipeout' }) do
        editor:command('Querent')
        editor:sees('shop PostgreSQL')
        editor:keys('g?')
        editor:sees('Write SQL for this connection')
        editor:keys('q')
        editor:sees_no('Write SQL for this connection')
        editor:command(how)
        editor:sees_no('shop PostgreSQL')
      end
    end,
  },
  {
    'the list opens and closes with the arrows and remembers its place',
    function()
      local editor = world.editor({ width = 130, height = 40 })
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:lua([[vim.fn.search('shop Post')]])
      editor:keys('<Right>')
      editor:sees('▸ customers')
      editor:lua([[vim.fn.search('functions')]])
      editor:keys('l')
      editor:sees('twice(n integer)')
      editor:lua([[vim.fn.search('twice')]])
      editor:keys('<CR>')
      editor:sees('CREATE OR REPLACE FUNCTION')
      editor:keys('q')
      editor:sees_no('CREATE OR REPLACE')
      editor:keys('h')
      editor:until_true([[return vim.api.nvim_get_current_line():find('functions') ~= nil]])
      editor:keys('<Left>')
      editor:sees_no('twice')
      editor:command('Querent')
      editor:sees_no('shop PostgreSQL')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:until_true([[return vim.api.nvim_get_current_line():find('functions') ~= nil]])
      editor:lua([[vim.fn.search('orders')]])
      editor:keys('l')
      editor:sees('customer_id')
      editor:lua([[vim.fn.search('customer_id')]])
      editor:keys('r')
      editor:sees('public.orders')
    end,
  },
  {
    'an open transaction shows in the tabs of all files',
    function()
      local editor = world.with('shop', 'begin;\n', { width = 120 })
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('edit ' .. world.file('beside.sql', 'select 1;\n'))
      editor:command('Querent connect shop')
      editor:sees('shop Tx')
      editor:command('Querent previous')
      editor:command('Querent rollback')
      editor:sees('the changes are undone')
      editor:sees_no('Tx')
    end,
  },
  {
    'the hint for the keys is the last to go when it gets narrow',
    function()
      for _, case in ipairs({ { 165, 'Tab next column' }, { 120, 'Enter whole value' }, { 100, 'S sort' }, { 64, 'g? keys' } }) do
        local editor = world.with('shop', 'select g from generate_series(1, 9000) g;\n', { width = case[1] })
        editor:keys('<CR>')
        editor:sees('first 5,000 rows')
        editor:goes_to_results()
        editor:sees(case[2])
        local first = editor:lua([[
          local window = require('querent.results').window()
          return vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(window), 0, 1, false)[1]
        ]])
        assert(vim.trim(first):find('g%? keys$'), first)
        assert(case[1] < 100 or vim.api.nvim_strwidth(vim.trim(first)) < case[1], first)
        world.close_all()
      end
    end,
  },
  {
    'no message makes Neovim wait for enter',
    function()
      local editor = world.with('shop', 'begin;\ncommit;\nselect 1;\n', { width = 80 })
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:is_done()
      world.querent('stop')
      editor:sees('the engine has ended')
      equal(editor:lua('return vim.api.nvim_get_mode().blocking'), false)
      editor:keys('2G<CR>')
      editor:sees('the transaction was lost, its changes are undone')
      -- One that is long, as from a database.
      editor:lua([[require('querent.util').warn(('a long message '):rep(20) .. 'with its end')]])
      editor:sees('with its end')
      equal(editor:lua('return vim.api.nvim_get_mode()'), { mode = 'n', blocking = false })
      editor:keys('3G<CR>')
      editor:sees('1 row')
      editor:sees_no('with its end')
    end,
  },
  {
    'the message about a running statement goes when that has ended',
    function()
      local editor = world.with('shop', 'select pg_sleep(60);\n')
      editor:keys('<CR>')
      editor:sees('running')
      editor:keys('<CR>')
      editor:sees('is still running')
      editor:keys('<C-c>')
      editor:sees('cancelled')
      editor:sees_no('is still running')
    end,
  },
  {
    'enter in a file without a connection asks for one and then runs',
    function()
      local editor = world.editor({ file = world.file('asks.sql', 'select 9 as nine;\n') })
      editor:sees('no connection')
      editor:keys('<CR>')
      editor:sees('Connection for asks.sql')
      editor:keys('shop<CR>')
      editor:sees('row 1 · nine')
    end,
  },
  {
    'the right mouse button shows no menu in the windows of the plugin',
    function()
      local editor = world.with('shop', 'select 1;\n', { before = 'vim.o.mouse = "a"', width = 120 })
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      for _, place in ipairs({ { 6, 5 }, { 24, 60 } }) do
        vim.rpcrequest(editor.channel, 'nvim_input_mouse', 'right', 'press', '', 0, place[1], place[2])
        vim.rpcrequest(editor.channel, 'nvim_input_mouse', 'right', 'release', '', 0, place[1], place[2])
        vim.wait(200)
        equal(editor:screen():find('Inspect', 1, true), nil)
      end
    end,
  },
}
