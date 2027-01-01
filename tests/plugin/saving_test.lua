--- Saving the changes of a result: what somebody else does meanwhile, transactions, lost
--- connections, and each kind of database.
local world = require('world')
local equal = world.equal

local function people(connection)
  world.querent('run', connection or 'shop', 'drop table if exists p')
  world.querent('run', connection or 'shop', 'create table p (id int primary key, name text, note text)')
  world.querent('run', connection or 'shop', "insert into p values (1, 'Ada', 'a'), (2, 'Eva', 'b'), (3, 'Bo', 'c')")
end

local function sql(statement)
  return world.querent('run', 'shop', statement):gsub('^[^\n]*\n', ''):gsub('\n+$', '')
end

local function names()
  return (sql('select string_agg(name, \' \' order by id) from p'))
end

local function open(connection, before)
  local editor = world.with(connection or 'shop', (before or '') .. 'select * from p order by id;\n', { width = 110 })
  if before then
    editor:keys('<CR>')
    editor:sees('transaction open')
    editor:is_done()
    editor:keys('j')
  end
  editor:keys('<CR>')
  editor:sees('row 1 ')
  editor:keys('<C-w>j')
  editor:sees('i change')
  return editor
end

local function save(editor, key)
  editor:keys(':w<CR>')
  editor:sees('No, go on editing')
  editor:answers(key or 'y')
end

local function server(kind, port)
  return {
    ('kind = "%s"'):format(kind),
    'host = "127.0.0.1"',
    ('port = %d'):format(port),
    'database = "querent"',
    'user = "querent"',
    'password = "querent"',
  }
end

--- A test for each kind of database, so that a computer without one of them can leave it out.
local function saves_changes(name, connection, columns)
  local t = 'e_' .. world.database:sub(-8)
  world.add_lines(name, connection)
  world.querent('run', name, ('create table %s (%s)'):format(t, columns))
  local ok, problem = xpcall(function()
    for _, person in ipairs({ 'Ada', 'Eva', 'Bo' }) do
      world.querent('run', name, ("insert into %s (name) values ('%s')"):format(t, person))
    end
    local editor = world.with(name, ('select * from %s order by id;\n'):format(t), { width = 110 })
    editor:keys('<CR>')
    editor:sees('row 1 ')
    editor:keys('<C-w>j')
    editor:sees('i change')
    editor:keys("<Tab>A's \\ ü<Tab>2024-02-29<CR>j0<Tab>gnjdd")
    editor:sees('2 changed, 1 deleted')
    -- Beginning with the first value that the database doesn't give.
    editor:keys('oNew<CR>')
    editor:sees('2 changed, 1 new, 1 deleted')
    save(editor)
    editor:sees('4 rows saved')
    local after = world.querent('run', name, ('select * from %s order by id'):format(t))
    assert(after:find("1\tAda's \\\\ ü\t2024%-02%-29") or after:find("1\tAda's \\ ü\t2024-02-29", 1, true), after)
    assert(after:find('2\t\\N\t\\N', 1, true), after)
    assert(not after:find('Bo'), after)
    assert(after:find('%d\tNew\t\\N'), after)
    -- With the number that the database has given.
    editor:sees(' │ New')
    editor:sees_no('<default>')
    -- Somebody else.
    world.querent('run', name, ("update %s set name = 'ADA' where id = 1"):format(t))
    editor:keys('gg0<Tab>AX<CR>')
    save(editor)
    editor:sees("'ADA' in the database")
    world.close_all()
  end, debug.traceback)
  world.querent('run', name, 'drop table ' .. t)
  world.querent('connection', 'remove', name, '--yes')
  if not ok then
    error(problem, 0)
  end
end

return {
  {
    'a row that somebody else has changed is shown and not overwritten',
    function()
      people()
      local one, other = open(), open()
      one:keys('<Tab>AX<CR>')
      one:sees('*AdaX')
      one:keys('jdd')
      other:keys('<Tab>AY<CR>')
      other:sees('*AdaY')
      save(other)
      other:sees('1 row saved')
      save(one)
      one:sees("! `name` is 'AdaY' in the database now, not 'Ada'")
      one:sees('!  1 │*AdaX')
      equal(names(), 'AdaY Eva Bo')
      -- Now the user has seen it, and decides.
      save(one)
      one:sees('2 rows saved')
      equal(names(), 'AdaX Bo')
      -- The other one has old rows by now.
      other:keys('j<Tab>AZ<CR>')
      save(other)
      other:sees("! this row isn't in the table any more")
      equal(names(), 'AdaX Bo')
      other:keys('u')
      other:sees_no('not saved')
    end,
  },
  {
    'what changes while the question is open is noticed too',
    function()
      people()
      local editor = open()
      editor:keys('<Tab>AX<CR>:w<CR>')
      editor:sees('Save on shop')
      sql("update p set name = 'Zoe' where id = 1")
      editor:answers('y')
      editor:sees("is 'Zoe' in the database now")
      equal(names(), 'Zoe Eva Bo')
      -- And a table that means something else by now.
      editor:keys(':w<CR>')
      editor:sees("name = 'Zoe'")
      sql('drop table p')
      editor:answers('y')
      editor:sees('not saved')
    end,
  },
  {
    'an error of the database stands at its row and nothing is saved',
    function()
      people()
      sql("alter table p add constraint short check (length(name) < 8)")
      local editor = open()
      editor:keys('<Tab>AX<CR>jA is too long<CR>')
      editor:sees('2 changed')
      save(editor)
      editor:sees('!  2 │*Eva is too long')
      editor:sees('! the database refuses this')
      editor:sees('│ new row for relation "p" violates check constraint "short"')
      equal(names(), 'Ada Eva Bo')
      editor:keys('u')
      editor:sees_no('refuses')
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'AdaX Eva Bo')
    end,
  },
  {
    'production asks in red and only enter by the user agrees',
    function()
      people()
      local editor = open('live')
      editor:keys('<Tab>AX<CR>')
      editor:sees('Ctrl-S saves')
      editor:click('saves')
      editor:sees('PRODUCTION: live')
      editor:sees('This changes the production database')
      editor:answers('<CR>')
      editor:sees('nothing was saved')
      equal(names(), 'Ada Eva Bo')
      -- No function that somebody could call from outside agrees to anything.
      editor:lua([[
        local client = require('querent.client')
        local session = require('querent.buffers').current_session()
        local tab = session.current
        _G.codes = {}
        local params = {
          session = session.id,
          connection = 'live',
          version = session.version,
          result = tab.id,
          changes = { { kind = 'update', row = 0, values = { { column = 1, value = 'Mallory' } } } },
          statements = { "update public.p set name = 'Mallory' where id = 1 and name = 'Ada'" },
          confirmed = true,
        }
        local function note(err) table.insert(_G.codes, err and err.code or 'worked') end
        vim.lsp.get_clients({ name = 'querent' })[1]:request('querent/save', params, note)
        client.send('querent/save', params, {}, function(_, err) note(err) end)
        _G.takes = { client.take_confirm() == nil, require('querent.session').take_save() == nil }
      ]])
      editor:until_true('return #_G.codes == 2')
      equal(editor:lua('return _G.codes'), { -32004, -32004 })
      equal(editor:lua('return _G.takes'), { true, true })
      equal(names(), 'Ada Eva Bo')
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'AdaX Eva Bo')
    end,
  },
  {
    'in an open transaction the changes wait for its commit',
    function()
      people()
      local editor = open('shop', 'begin;\n')
      editor:keys('<Tab>AX<CR>:w<CR>')
      editor:sees('It stays open')
      editor:answers('y')
      editor:sees('1 row changed in the open transaction')
      editor:sees('transaction open')
      equal(names(), 'Ada Eva Bo')
      editor:command('Querent rollback')
      editor:sees('what was saved is undone')
      equal(names(), 'Ada Eva Bo')
      -- The old rows can't do harm.
      editor:keys('AY<CR>')
      save(editor)
      editor:sees("is 'Ada' in the database now")
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'AdaXY Eva Bo')
    end,
  },
  {
    'a lost connection is opened again and an engine that ends leaves the changes on the screen',
    function()
      people()
      local editor = open()
      editor:keys('<Tab>AX<CR>')
      world.disconnect_all()
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'AdaX Eva Bo')
      editor:keys('AY<CR>')
      editor:sees('*AdaXY')
      editor:sees('Ctrl-S saves')
      world.querent('stop')
      editor:until_true([[return not require('querent.client').is_running()]])
      editor:sees_no('Ctrl-S saves')
      editor:keys(':w<CR>')
      editor:sees('the engine doesn\'t have these rows any more')
      editor:sees('*AdaXY')
      equal(names(), 'AdaX Eva Bo')
    end,
  },
  {
    'rows that nobody can save any more are not changed either, and the reason is the true one',
    function()
      people()
      local editor = open()
      editor:type('<C-w>k')
      editor:command('Querent connect reports')
      editor:until_true('return vim.b.querent == "reports"')
      editor:type('<C-w>j')
      editor:until_true('return vim.w.querent == "results"')
      editor:sees_no('i change')
      for _, keys in ipairs({ 'i', 'A', 'dd', 'o' }) do
        editor:type(keys)
        editor:sees('these rows are from shop, and the file has')
        editor:type('<Esc>l')
        editor:lua('require("querent.util").clear_message()')
        editor:sees_no('these rows are from')
      end
      equal(editor:lua('return require("querent.buffers").current_session().current.unsaved'), 0)
      -- The same connection as before is another session all the same.
      editor:type('<C-w>k')
      editor:command('Querent connect shop')
      editor:until_true('return vim.b.querent == "shop"')
      editor:type('<C-w>j')
      editor:until_true('return vim.w.querent == "results"')
      editor:type('i')
      editor:sees('the engine doesn\'t have these rows any more')
      editor:sees_no('has ended')
    end,
  },
  {
    'the line above the rows names no key that changes them once the engine has ended',
    function()
      people()
      local editor = open()
      world.querent('stop')
      editor:sees_no('i change')
      editor:sees('whole value')
    end,
  },
  {
    'when nobody can know whether it was saved nobody claims to',
    function()
      people()
      local port, arm = world.dropping_port(54329, { answer = 'commit' })
      world.add_connection('drops', 'tls = "disable"', { port = port })
      local editor = open('drops')
      editor:keys('<Tab>AX<CR>')
      arm()
      save(editor)
      editor:sees('Nobody knows')
      editor:sees('*AdaX')
      equal(names(), 'AdaX Eva Bo', 'it was, and nobody heard')
      editor:keys(':w<CR>')
      editor:sees('Nobody knows whether the last attempt has worked')
      editor:answers('y')
      editor:sees('nothing left to save')
      world.querent('connection', 'remove', 'drops', '--yes')
    end,
  },
  {
    'a save that waits for a lock can be cancelled',
    function()
      people()
      local editor = open()
      local other = world.with('shop', "begin;\nupdate p set note = 'locked' where id = 1;\n")
      other:keys('g<CR>')
      other:sees('1 row changed')
      editor:keys('<Tab>AX<CR>')
      save(editor)
      editor:sees('running')
      -- A change now would be part of nothing.
      editor:keys('a')
      editor:sees('just being saved')
      editor:keys('dd')
      editor:keys('<C-c>')
      editor:sees('not saved')
      editor:sees('*AdaX')
      equal(editor:screen():find('deleted', 1, true), nil)
      equal(names(), 'Ada Eva Bo')
    end,
  },
  {
    'a change of the connection is noticed',
    function()
      people()
      local database = world.other_database('_moved')
      world.add_connection('moves')
      local editor = open('moves')
      editor:keys('<Tab>AX<CR>')
      world.edit_connection('moves', nil, { database = database })
      editor:keys(':w<CR>')
      editor:sees('has been changed since')
      equal(names(), 'Ada Eva Bo')
      world.querent('connection', 'remove', 'moves', '--yes')
    end,
  },
  {
    'rows are changed in the same way in sqlite',
    function()
      saves_changes('lite', {
        'kind = "sqlite"',
        ('database = "%s"'):format(world.file('edit.db', '')),
      }, 'id integer primary key, name text, born date')
    end,
  },
  {
    'rows are changed in the same way in mysql',
    function()
      saves_changes('my', server('mysql', 33069), 'id int auto_increment primary key, name varchar(40), born date')
    end,
  },
  {
    'rows are changed in the same way in mariadb',
    function()
      saves_changes('maria', server('mysql', 33079), 'id int auto_increment primary key, name varchar(40), born date')
    end,
  },
  {
    'rows are changed in the same way in oracle',
    function()
      saves_changes(
        'ora',
        server('oracle', 15219),
        'id number generated by default as identity primary key, name varchar2(40), born date'
      )
    end,
  },
  {
    'a conflict stays until its row is settled and the next question names what gets lost',
    function()
      people()
      local editor = open()
      editor:keys('<Tab>AX<CR>jAX<CR>')
      editor:sees('2 changed')
      sql("update p set name = 'Mei' where id = 1")
      save(editor)
      editor:sees("is 'Mei' in the database now")
      editor:sees('`:w` again writes yours over it, U takes theirs')
      -- `u` takes back the last step, which was in another row. The warning stays.
      editor:keys('u')
      editor:sees('1 changed, not saved')
      editor:sees('!  1 │*AdaX')
      editor:sees('U takes theirs')
      editor:keys(':w<CR>')
      editor:sees('It overwrites what somebody else has changed')
      editor:sees("! 'Mei', which somebody else has put into `name`, gets lost")
      editor:answers('<CR>')
      editor:sees_no('gets lost')
      -- Another value in the same place still overwrites theirs.
      editor:keys('gg0<Tab>sZoe<CR>')
      editor:sees('~  1 │*Zoe')
      editor:sees_no('U takes theirs')
      editor:keys(':w<CR>')
      editor:sees("! 'Mei', which somebody else")
      editor:answers('<CR>')
      editor:sees_no('gets lost')
      editor:keys('U')
      editor:sees('1 │ Mei')
      editor:sees_no('not saved')
      equal(names(), 'Mei Eva Bo')
      -- What they have written isn't overwritten by typing the same.
      editor:keys('sNew<CR>')
      sql("update p set name = 'Kim' where id = 1")
      save(editor)
      editor:sees("is 'Kim' in the database now")
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'New Eva Bo')
    end,
  },
  {
    'a change of a row that is gone can only be dropped',
    function()
      people()
      local editor = open()
      editor:keys('<Tab>AX<CR>jAX<CR>')
      editor:sees('2 changed')
      sql('delete from p where id = 1')
      save(editor)
      editor:sees('this row isn\'t in the table any more')
      editor:sees('U drops your change')
      editor:keys('j:w<CR>')
      editor:sees('not saved: this row isn\'t in the table any more. U drops your change')
      equal(editor:screen():find('Save on', 1, true), nil)
      editor:keys('U')
      editor:sees('1 changed')
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'EvaX Bo')
    end,
  },
  {
    'an old value is shortened only where one sees it and a key shows all of it',
    function()
      people()
      local long = ('a sentence that goes on and on, '):rep(4)
      sql(("update p set note = '%s' where id = 1"):format(long .. 'to its end'))
      local editor = open()
      editor:keys('<Tab><Tab>sshort<CR>jdd:w<CR>')
      editor:sees('Save on shop')
      editor:sees("note = 'short'")
      editor:sees('… (as it was read)')
      equal(editor:screen():find('to its end', 1, true), nil)
      -- What a deleted row was.
      editor:sees('Eva · b')
      editor:sees('Show the old values in full')
      editor:answers('f')
      editor:sees('to its end')
      editor:sees_no('as it was read')
      editor:answers('y')
      editor:sees('2 rows saved')
      equal(names(), 'Ada Bo')
    end,
  },
  {
    'a click on an answer leaves the cursor in the table alone',
    function()
      people()
      local editor = open()
      editor:keys('G<Tab>AX<CR>:w<CR>')
      editor:sees('Yes, save it')
      vim.wait(400)
      editor:click('Yes, save it')
      editor:sees('1 row saved')
      editor:sees('row 3 · name')
      equal(names(), 'Ada Eva BoX')
    end,
  },
  {
    'known mistakes are found before the question',
    function()
      sql('drop table if exists strict')
      sql('create table strict (id int primary key, code varchar(4) not null, day date)')
      sql("insert into strict values (1, 'a', null)")
      local editor = world.with('shop', 'select * from strict;\n', { width = 110 })
      editor:keys('<CR>')
      editor:sees('row 1 ')
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('<Tab>stoo long<Tab>03/02/2024<CR>')
      editor:sees('1 changed')
      editor:keys(':w<CR>')
      editor:sees('room for 4')
      editor:sees('write a date as `2024-01-31`')
      equal(editor:screen():find('Save on', 1, true), nil)
      editor:keys('gg0<Tab>gn:w<CR>')
      editor:sees('`code` can\'t be null')
    end,
  },
  {
    'a transaction that ends with its savepoint is lost and the changes stay',
    function()
      people()
      local port, arm = world.dropping_port(54329, { request = 'release savepoint querent_rows' })
      world.add_connection('drops', 'tls = "disable"', { port = port })
      local editor = open('drops', 'begin;\n')
      editor:keys('<Tab>AX<CR>:w<CR>')
      editor:sees('No, go on editing')
      arm()
      editor:answers('y')
      editor:sees('not saved')
      editor:sees('transaction lost')
      editor:sees('Your changes are still here')
      editor:sees('*AdaX')
      equal(names(), 'Ada Eva Bo')
      world.querent('connection', 'remove', 'drops', '--yes')
    end,
  },
  {
    'in a new session without the old settings a save asks again',
    function()
      people()
      sql('drop table if exists days')
      sql('create table days (id int primary key, day date)')
      sql('insert into days values (1, null)')
      local editor = world.with('shop', "set datestyle = 'SQL, DMY';\nselect * from days;\n", { width = 110 })
      editor:keys('<CR>')
      editor:sees('done, ')
      editor:is_done()
      editor:keys('j<CR>')
      editor:sees('row 1 ')
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('<Tab>s2024-02-03<CR>:w<CR>')
      editor:sees('No, go on editing')
      world.disconnect_all()
      editor:answers('y')
      editor:sees('Now this runs in a new session')
      equal(sql('select count(day) from days'), '0')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(sql("select to_char(day, 'YYYY-MM-DD') from days"), '2024-02-03')
    end,
  },
  {
    'a copied row has the digits that mysql hides and says so where it can not',
    function()
      local t = 'f_' .. world.database:sub(-8)
      world.add_lines('my', {
        'kind = "mysql"',
        'host = "127.0.0.1"',
        'port = 33069',
        'database = "querent"',
        'user = "querent"',
        'password = "querent"',
      })
      world.querent('run', 'my', ('create table %s (id int auto_increment primary key, f float)'):format(t))
      local ok, problem = xpcall(function()
        world.querent('run', 'my', ('insert into %s (f) values (3.14159274), (16777217)'):format(t))
        local editor = world.with('my', ('select * from %s order by id;\n'):format(t), { width = 110 })
        editor:keys('<CR>')
        editor:sees('row 1 ')
        editor:keys('<C-w>j')
        editor:sees('i change')
        editor:keys('yp')
        editor:sees('3.14159274')
        editor:keys('gg')
        world.querent('run', 'my', ('update %s set f = 1 where id = 1'):format(t))
        editor:keys('yp')
        editor:sees('`f` is rounded here')
        editor:keys('Uggj')
        editor:sees_no('is rounded here')
        editor:keys('yp:w<CR>')
        editor:sees('16777216')
        editor:answers('y')
        editor:sees('2 rows saved')
        -- The server shows only six digits of it, which is no other number.
        equal(editor:screen():find('something else', 1, true), nil)
        local count = world.querent('run', 'my', ('select count(*) from %s where f = 16777216'):format(t))
        assert(count:find('\n2'), count)
      end, debug.traceback)
      world.querent('run', 'my', 'drop table ' .. t)
      world.querent('connection', 'remove', 'my', '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  },
  {
    'a key that is held back during a save finds its own row',
    function()
      -- A save waits until somebody lets it go on.
      local function waiting()
        people()
        sql("create or replace function waits() returns trigger language plpgsql as 'begin perform pg_advisory_xact_lock_shared(78); return coalesce(new, old); end'")
        sql('create trigger waits before update or delete on p for each row execute function waits()')
        local editor = open()
        -- However busy the computer is.
        editor:lua([[
          local util = require('querent.util')
          local hold = util.hold
          util.hold = function(is_done) return hold(is_done, 60000) end
        ]])
        return editor
      end
      for _, case in ipairs({
        -- The row of Ada goes, and Eva comes to its place.
        { 'jdd', '×  2 │ Eva', "id = 2" },
        { 'jjdd', '×  3 │ Bo', "id = 3" },
        { 'jgn', '~  2 │*<null>' },
        { 'jAnew<CR>', '~  2 │*Evanew' },
        { 'jVjsboth<CR>', '~  3 │*both' },
        { 'jypXX', '+' },
      }) do
        local editor = waiting()
        local holder = world.with('shop', 'select pg_advisory_lock(78);\nselect pg_advisory_unlock(78);\n')
        holder:keys('<CR>')
        holder:sees('1 row')
        holder:is_done()
        editor:keys('<Tab>dd')
        editor:sees('1 deleted')
        save(editor)
        editor:sees('saving…')
        editor:keys(case[1])
        vim.wait(300)
        holder:keys('j<CR>')
        editor:sees(case[2])
        editor:sees_no('saving…')
        if case[3] then
          editor:keys(':w<CR>')
          editor:sees('where ' .. case[3])
          editor:answers('<CR>')
        end
        equal(names(), 'Eva Bo')
        world.close_all()
      end
    end,
  },
  {
    'a change that comes while the rows are read again is not thrown away',
    function()
      people()
      sql('drop table if exists many')
      sql('create table many as select g as id, null::text as name from generate_series(1, 6000) g')
      sql('alter table many add primary key (id)')
      local function run_with(statement, name)
        local holder = world.with('shop', ('begin;\nlock table %s;\nrollback;\n'):format(name))
        local editor = world.with('shop', statement .. ';\n', { width = 120 })
        editor:keys('<CR>')
        editor:sees('row 1 ')
        editor:keys('<C-w>j')
        editor:sees('i change')
        holder:keys('<CR>')
        holder:sees('transaction open')
        holder:is_done()
        holder:keys('j<CR>')
        -- Not only `done`: the `begin` before has said that.
        holder:sees(('lock table %s;   done, '):format(name))
        holder:is_done()
        return editor, function()
          holder:keys('j<CR>')
          editor:is_done()
        end
      end
      -- More rows, asked for without any change.
      local editor, let_go = run_with('select * from many order by id', 'many')
      editor:keys('M')
      editor:sees('running')
      editor:keys('jdd')
      editor:sees('1 deleted')
      let_go()
      editor:sees('Its rows are in the next tab')
      editor:sees('×    2 │')
      editor:keys('L')
      editor:sees('6,000 rows')
      editor:keys('H')
      editor:sees('1 deleted, not saved')
      world.close_all()
      -- And after an answer that gave up only what was there.
      editor, let_go = run_with('select * from p order by id', 'p')
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      editor:keys('<C-w>k<CR>')
      editor:sees('Run it again')
      editor:answers('d')
      editor:sees('running')
      editor:keys('<C-w>jjdd')
      editor:sees('1 changed, 1 deleted')
      let_go()
      editor:sees('Its rows are in the next tab')
      editor:sees('1 changed, 1 deleted')
      equal(names(), 'Ada Eva Bo')
    end,
  },
  {
    'the cursor stays on its row when the rows come again in another order',
    function()
      people()
      local editor = world.with('shop', 'select p.*, 1 as one from p order by name desc;\n', { width = 110 })
      editor:keys('<CR>')
      editor:sees('row 1 ')
      editor:keys('<C-w>j')
      editor:sees('i change')
      -- Eva becomes the last one. The statement runs again by itself, for what it computes.
      editor:keys('<Tab>sAaron<CR>')
      editor:sees('*Aaron')
      save(editor)
      editor:sees('row 3 · name')
      editor:is_done()
      editor:keys('dd')
      editor:sees('×  2 │ Aaron')
      editor:keys('u')
      editor:sees_no('not saved')
      -- Whoever has changed something by then is asked nothing.
      editor:keys('sZoe<CR>')
      editor:sees('*Zoe')
      editor:keys(':w<CR>')
      editor:sees('No, go on editing')
      editor:answers('ydd')
      editor:sees('1 deleted')
      editor:is_done()
      equal(editor:screen():find('Run it again', 1, true), nil)
      editor:sees('×  2 │ Zoe')
      equal(names(), 'Ada Zoe Bo')
    end,
  },
  {
    'an interval asks once more when the settings can be others',
    function()
      sql('drop table if exists spans')
      sql('create table spans (id int primary key, its interval)')
      sql("insert into spans values (1, null)")
      local editor = world.with('shop', "select * from spans;\nset intervalstyle = 'postgres';\n", { width = 110 })
      editor:keys('<CR>')
      editor:sees('row 1 ')
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('<Tab>s1 day<CR>')
      editor:sees('*1 day')
      editor:keys('<C-w>kj<CR>')
      editor:sees('done')
      editor:is_done()
      editor:keys('<C-w>jH')
      editor:sees('*1 day')
      save(editor)
      editor:sees('means what the settings of this session say')
      equal(sql('select count(its) from spans'), '0')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(sql('select its from spans'), '1 day')
    end,
  },
  {
    'an answer that gives changes up covers no newer ones',
    function()
      people()
      local editor = open()
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      -- While the question is open, a program of the user changes something.
      local function change_behind(keys, title)
        editor:keys(keys)
        editor:sees(title)
        editor:lua([[
          local tab = require('querent.session').all[1].tabs[1]
          tab.edits.cells[2] = { nil, 'newer' }
          tab.unsaved, tab.turn = 2, tab.turn + 1
        ]])
      end
      for _, case in ipairs({ { 'gX', 'Close this result', 'd' }, { ':qa<CR>', 'Leave Neovim', 'd' }, { ':e!<CR>', 'Take back all changes', 'y' } }) do
        change_behind(case[1], case[2])
        editor:answers(case[3])
        editor:sees('other changes since the question')
        equal(editor:lua([[return require('querent.session').all[1].tabs[1].unsaved]]), 2, case[2])
        editor:lua([[require('querent.util').clear_message()]])
      end
      equal(editor.ended, nil)
    end,
  },
  {
    'a key that is held back finds a row whose key the save has changed',
    function()
      people()
      sql("create or replace function waits() returns trigger language plpgsql as 'begin perform pg_advisory_xact_lock_shared(79); return coalesce(new, old); end'")
      sql('create trigger waits before update or delete on p for each row execute function waits()')
      local holder = world.with('shop', 'select pg_advisory_lock(79);\nselect pg_advisory_unlock(79);\n')
      local function let_go()
        holder:keys('2G<CR>')
        holder:sees('pg_advisory_unlock ')
        holder:is_done()
      end
      local function lock()
        holder:keys('1G<CR>')
        holder:sees('pg_advisory_lock ')
        holder:is_done()
      end
      local editor = open()
      editor:lua([[
        local util = require('querent.util')
        local hold = util.hold
        util.hold = function(is_done) return hold(is_done, 60000) end
      ]])
      -- The keys move up by one, so the old key of Ada is another row now.
      editor:keys('s2<CR>js3<CR>js4<CR>gg')
      editor:sees('3 changed')
      lock()
      save(editor)
      editor:sees('saving…')
      editor:keys('dd')
      vim.wait(200)
      let_go()
      editor:sees('×  2 │ Ada')
      editor:keys('u')
      editor:sees_no('not saved')
      -- A row that goes takes the key with it, and says so.
      editor:keys('ggdd')
      editor:sees('1 deleted')
      lock()
      save(editor)
      editor:sees('saving…')
      editor:keys('gn')
      vim.wait(200)
      let_go()
      editor:sees('So it did nothing')
      editor:sees_no('not saved')
      -- What is pasted after a key that has to wait goes into the value that it opens.
      editor:answers('gg<Tab>gn')
      editor:sees('1 changed')
      lock()
      save(editor)
      editor:sees('saving…')
      editor:keys('jA\27[200~ und mehr\27[201~')
      vim.wait(200)
      let_go()
      editor:sees('Bo und mehr')
      editor:keys('<CR>')
      editor:sees('*Bo und mehr')
    end,
  },
  {
    'a change that somebody else has made as well counts no more',
    function()
      people()
      local editor = open()
      editor:keys('<Tab>ssame<CR>jssame<CR>jssame<CR>')
      editor:sees('3 changed')
      sql("update p set name = 'same' where id = 1")
      save(editor)
      editor:sees('2 changed, not saved')
      editor:sees('Save once more for the others')
      editor:keys(':w<CR>')
      editor:sees('2 rows of p on shop: 2 changed')
      editor:sees("name: 'same' in 2 rows")
      editor:answers('y')
      editor:sees('2 rows saved')
      equal(names(), 'same same same')
    end,
  },
  {
    'a selection ends when its rows change and a key pressed before keeps them',
    function()
      sql("create or replace function waits() returns trigger language plpgsql as 'begin perform pg_advisory_xact_lock_shared(80); return coalesce(new, old); end'")
      local holder = world.with('shop', 'select pg_advisory_lock(80);\nselect pg_advisory_unlock(80);\n')
      local DELETED = { above = 1, inside = 4, below = 6 }
      local SELECT = { up = '5GVkk', down = '3GVjj' }

      --- A result with six rows, whose row `gone` is just being deleted while 3 to 5 are selected.
      local function during_a_save(gone, direction)
        sql('drop table if exists picked')
        sql("create table picked as select g as id, 'n' || g as name from generate_series(1, 6) g")
        sql('alter table picked add primary key (id)')
        sql('create trigger waits before delete on picked for each row execute function waits()')
        local editor = world.with('shop', 'select * from picked order by id;\n', { width = 110 })
        editor:keys('<CR>')
        editor:sees('row 1 ')
        editor:keys('<C-w>j')
        editor:sees('i change')
        -- However busy the computer is.
        editor:lua([[
          local util = require('querent.util')
          local hold = util.hold
          util.hold = function(is_done) return hold(is_done, 60000) end
          util.PAUSE = 60000000000
        ]])
        editor:keys('<Tab>yc' .. DELETED[gone] .. 'Gdd')
        editor:sees('1 deleted')
        holder:keys('1G<CR>')
        holder:sees('pg_advisory_lock ')
        holder:is_done()
        save(editor)
        editor:sees('saving…')
        editor:keys(SELECT[direction])
        editor:until_true([[return vim.api.nvim_get_mode().mode == 'V' and vim.fn.line('v') ~= vim.fn.line('.')]])
        return editor
      end
      local function let_go(editor)
        holder:keys('2G<CR>')
        holder:sees('pg_advisory_unlock ')
        holder:is_done()
        editor:sees_no('saving…')
        editor:is_done()
      end
      --- What the changes are, by the ids of the rows.
      local function marked(editor)
        return editor:lua([[
          local results = require('querent.results')
          local tab = require('querent.buffers').current_session().current
          local found = {}
          for row in pairs(tab.edits and tab.edits.deleted or {}) do
            table.insert(found, results.cells(tab, row)[1] .. ' goes')
          end
          for row, its in pairs(tab.edits and tab.edits.cells or {}) do
            local value = its[2]
            table.insert(found, results.cells(tab, row)[1] .. '=' .. (value == vim.NIL and 'null' or tostring(value)) .. (its[1] and '!' or ''))
          end
          table.sort(found)
          return found
        ]])
      end

      -- The rows change first. Whatever comes right behind does nothing.
      for gone in pairs(DELETED) do
        for direction in pairs(SELECT) do
          local what = gone .. ' ' .. direction
          local editor = during_a_save(gone, direction)
          let_go(editor)
          editor:sees('please select again')
          editor:sees('1 row saved')
          equal(editor:lua([[return vim.api.nvim_get_mode().mode]]), 'n', what)
          editor:lua([[_G.copied = 'nothing']])
          for _, keys in ipairs({ 'd', 'cgone', 's', 'p', 'gn', 'y' }) do
            editor:keys(keys)
          end
          -- Nor does a paste of the terminal, in one piece or in parts.
          editor:lua([[
            vim.api.nvim_paste('one\ntwo', true, -1)
            for phase, part in ipairs({ 'be', 'gin', 'end' }) do
              vim.api.nvim_paste(part, true, phase)
            end
          ]])
          vim.wait(200)
          equal(marked(editor), {}, what)
          equal(editor:lua([[return { vim.api.nvim_get_mode().mode, _G.copied }]]), { 'n', 'nothing' }, what)
          -- And a new selection is one again.
          editor:keys('<Esc>')
          vim.wait(200)
          editor:keys('ggVjd')
          editor:sees('2 deleted')
          equal(#marked(editor), 2, what)
          editor:keys('u')
          editor:sees_no('2 deleted')
          editor:lua([[vim.api.nvim_paste('pasted', true, -1)]])
          editor:sees('*pasted')
          world.close_all(holder)
        end
      end

      -- The key comes first. It keeps its rows, or does nothing when one of them is gone.
      local up = false
      for keys, wanted in pairs({ d = ' goes', ['cnew<CR>'] = '=new', ['snew<CR>'] = '=new', p = '=n1', gn = '=null' }) do
        for gone in pairs(DELETED) do
          up = not up
          local what = keys .. ' ' .. gone .. (up and ' up' or ' down')
          local editor = during_a_save(gone, up and 'up' or 'down')
          editor:keys(keys)
          vim.wait(200)
          let_go(editor)
          if gone == 'inside' then
            editor:sees('did nothing')
            equal(marked(editor), {}, what)
          else
            editor:sees('not saved')
            equal(marked(editor), { '3' .. wanted, '4' .. wanted, '5' .. wanted }, what)
          end
          world.close_all(holder)
        end
      end
      -- The first half of a key waits no longer than its selection. The next key, much later, is a new one.
      local editor = during_a_save('above', 'up')
      editor:lua([[
        local read = vim.fn.getcharstr
        vim.fn.getcharstr = function(...)
          _G.is_reading = true
          local key = read(...)
          _G.is_reading = false
          return key
        end
      ]])
      editor:keys('g')
      editor:until_true('return _G.is_reading == true')
      let_go(editor)
      editor:sees('please select again')
      editor:until_true('return _G.is_reading == false')
      -- As if the usual pause was over.
      editor:lua([[require('querent.util').PAUSE = 0]])
      editor:keys('V')
      editor:until_true([[return vim.api.nvim_get_mode().mode == 'V']])
      editor:keys('kgn')
      editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
      equal(#marked(editor), 2)
      world.close_all(holder)

      -- Copying waits for nothing.
      editor = during_a_save('above', 'up')
      editor:keys('y')
      editor:sees('3 rows as CSV')
      equal(editor:lua('return _G.copied'), '3,n3\n4,n4\n5,n5\n')
      let_go(editor)

      -- The same for rows that a new run replaces, and for a refusal.
      people()
      editor = open()
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      editor:lua([[
        vim.api.nvim_input('jVj')
      ]])
      editor:until_true([[return vim.api.nvim_get_mode().mode == 'V']])
      editor:lua([[
        local tab = require('querent.buffers').current_session().current
        require('querent.results').draw_changes(tab)
      ]])
      editor:sees('please select again')
      equal(editor:lua([[return vim.api.nvim_get_mode().mode]]), 'n')
    end,
  },
  {
    'the reason of a conflict comes onto the screen when it ends a selection',
    function()
      for _, keys in ipairs({ '', 'Vk' }) do
        people()
        local editor = world.with('shop', 'select * from p order by id;\n', { width = 110, height = 14 })
        editor:keys('<CR>')
        editor:sees('row 1 ')
        editor:keys('<C-w>j')
        editor:sees('i change')
        editor:lua([[
          local util = require('querent.util')
          local hold = util.hold
          util.hold = function(is_done) return hold(is_done, 60000) end
        ]])
        editor:keys('G<Tab>AX<CR>')
        editor:sees('*BoX')
        local other = world.with('shop', "begin;\nupdate p set name = 'Other' where id = 3;\ncommit;\n")
        other:keys('<CR>')
        other:sees('transaction open')
        other:is_done()
        other:keys('j<CR>')
        other:sees('1 row')
        other:is_done()
        save(editor)
        editor:sees('saving…')
        editor:keys(keys)
        if keys ~= '' then
          editor:until_true([[return vim.api.nvim_get_mode().mode == 'V' and vim.fn.line('v') ~= vim.fn.line('.')]])
        end
        other:keys('j<CR>')
        editor:sees("! `name` is 'Other' in the database now, not 'Bo'")
        editor:sees('`:w` again writes yours over it')
        editor:sees(keys == '' and 'not saved: ' or 'Please select again')
        world.close_all()
      end
    end,
  },
  {
    'Neovim leaves with its terminal, whatever waits in it, and its transaction is undone',
    function()
      people()
      local other = world.with('shop', "begin;\nupdate p set name = 'Other' where id = 1;\n")
      other:keys('<CR>')
      other:sees('transaction open')
      other:keys('j<CR>')
      other:sees('1 row')
      other:is_done()
      for what, keys in pairs({
        ['a paste behind a key behind a save'] = 'jA\27[200~ und mehr\27[201~',
        ['a key behind a save'] = 'jdd',
        ['half of a key'] = 'g',
        ['a question'] = ':w<CR>',
        ['a value'] = 'snew text',
        ['a command'] = ':echo 1',
        ['a message of Neovim'] = ':echo "1\\n2\\n3"<CR>',
      }) do
        local editor = open()
        editor:lua([[
          local util = require('querent.util')
          local hold = util.hold
          util.hold = function(is_done) return hold(is_done, 60000) end
        ]])
        editor:keys('<Tab>AX<CR>')
        editor:sees('*AdaX')
        if what:find('save') then
          save(editor)
          editor:sees('saving…')
        end
        editor:keys(keys)
        vim.wait(300)
        assert(editor:loses_its_terminal(), 'Neovim goes on without its terminal: ' .. what)
      end
      assert(other:loses_its_terminal(), 'Neovim goes on without its terminal: a transaction')
      -- This would wait for the lock of a transaction that is still open.
      sql("update p set note = 'free' where id = 1")
      equal(names(), 'Ada Eva Bo')
    end,
  },
}
