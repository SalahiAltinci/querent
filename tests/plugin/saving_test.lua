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

return {
  {
    'a row that somebody else has changed is shown and not overwritten',
    function()
      people()
      local one, other = open(), open()
      one:keys('<Tab>aX<CR>')
      one:sees('*AdaX')
      one:keys('jdd')
      other:keys('<Tab>aY<CR>')
      other:sees('*AdaY')
      save(other)
      other:sees('1 row saved')
      save(one)
      one:sees("! `name` is now 'AdaY' in the database, and was 'Ada' here")
      one:sees('! 1 │*AdaX')
      equal(names(), 'AdaY Eva Bo')
      -- Now the user has seen it, and decides.
      save(one)
      one:sees('2 rows saved')
      equal(names(), 'AdaX Bo')
      -- The other one has old rows by now.
      other:keys('j<Tab>aZ<CR>')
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
      editor:keys('<Tab>aX<CR>:w<CR>')
      editor:sees('Save on shop')
      sql("update p set name = 'Zoe' where id = 1")
      editor:answers('y')
      editor:sees("is now 'Zoe'")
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
      editor:keys('<Tab>aX<CR>ja is too long<CR>')
      editor:sees('2 changed')
      save(editor)
      editor:sees('! 2 │*Eva is too long')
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
      editor:keys('<Tab>aX<CR>')
      editor:sees(':w saves')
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
      editor:keys('<Tab>aX<CR>:w<CR>')
      editor:sees('It stays open')
      editor:answers('y')
      editor:sees('1 row changed in the open transaction')
      editor:sees('transaction open')
      equal(names(), 'Ada Eva Bo')
      editor:command('Querent rollback')
      editor:sees('what was saved is undone')
      equal(names(), 'Ada Eva Bo')
      -- The old rows can't do harm.
      editor:keys('aY<CR>')
      save(editor)
      editor:sees("is now 'Ada'")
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
      editor:keys('<Tab>aX<CR>')
      world.disconnect_all()
      save(editor)
      editor:sees('1 row saved')
      equal(names(), 'AdaX Eva Bo')
      editor:keys('aY<CR>')
      world.querent('stop')
      editor:until_true([[return not require('querent.client').is_running()]])
      editor:keys(':w<CR>')
      editor:sees('the engine has ended since')
      editor:sees('*AdaXY')
      equal(names(), 'AdaX Eva Bo')
    end,
  },
  {
    'when nobody can know whether it was saved nobody claims to',
    function()
      people()
      local port, arm = world.dropping_port(54329, { answer = 'commit' })
      world.add_connection('drops', 'tls = "disable"', { port = port })
      local editor = open('drops')
      editor:keys('<Tab>aX<CR>')
      arm()
      save(editor)
      editor:sees('Nobody knows')
      editor:sees('*AdaX')
      equal(names(), 'AdaX Eva Bo', 'it was, and nobody heard')
      editor:keys(':w<CR>')
      editor:sees('Nobody knows whether the last attempt has worked')
      editor:answers('y')
      editor:sees("is now 'AdaX'")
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
      editor:keys('<Tab>aX<CR>')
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
      editor:keys('<Tab>aX<CR>')
      world.edit_connection('moves', nil, { database = database })
      editor:keys(':w<CR>')
      editor:sees('has been changed since')
      equal(names(), 'Ada Eva Bo')
      world.querent('connection', 'remove', 'moves', '--yes')
    end,
  },
  {
    'every kind of database saves changes in the same way',
    function()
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
      local t = 'e_' .. world.database:sub(-8)
      for name, its in pairs({
        my = { server('mysql', 33069), 'id int auto_increment primary key, name varchar(40), born date' },
        maria = { server('mysql', 33079), 'id int auto_increment primary key, name varchar(40), born date' },
        lite = {
          { 'kind = "sqlite"', ('database = "%s"'):format(world.file('edit.db', '')) },
          'id integer primary key, name text, born date',
        },
        ora = {
          server('oracle', 15219),
          'id number generated by default as identity primary key, name varchar2(40), born date',
        },
      }) do
        world.add_lines(name, its[1])
        world.querent('run', name, ('create table %s (%s)'):format(t, its[2]))
        local ok, problem = xpcall(function()
          for _, person in ipairs({ 'Ada', 'Eva', 'Bo' }) do
            world.querent('run', name, ("insert into %s (name) values ('%s')"):format(t, person))
          end
          local editor = world.with(name, ('select * from %s order by id;\n'):format(t), { width = 110 })
          editor:keys('<CR>')
          editor:sees('row 1 ')
          editor:keys('<C-w>j')
          editor:sees('i change')
          editor:keys("<Tab>a's \\ ü<Tab>2024-02-29<CR>j0<Tab>gnjdd")
          editor:sees('2 changed, 1 deleted')
          editor:keys('o<Tab>iNew<CR>')
          editor:sees('2 changed, 1 new, 1 deleted')
          save(editor)
          editor:sees('4 rows saved')
          local after = world.querent('run', name, ('select * from %s order by id'):format(t))
          assert(after:find("1\tAda's \\\\ ü\t2024%-02%-29") or after:find("1\tAda's \\ ü\t2024-02-29", 1, true), name .. ': ' .. after)
          assert(after:find('2\t\\N\t\\N', 1, true), name .. ': ' .. after)
          assert(not after:find('Bo'), name .. ': ' .. after)
          assert(after:find('%d\tNew\t\\N'), name .. ': ' .. after)
          -- With the number that the database has given.
          editor:sees(' │ New')
          editor:sees_no('<default>')
          -- Somebody else.
          world.querent('run', name, ("update %s set name = 'ADA' where id = 1"):format(t))
          editor:keys('gg0<Tab>aX<CR>')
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
    end,
  },
}
