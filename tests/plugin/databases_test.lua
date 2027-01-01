--- The same plugin with each kind of database: how a transaction ends, and what only one of them
--- has.
local world = require('world')
local equal = world.equal

--- A name that nobody else on the shared server has.
local function own(name)
  return ('%s_%s'):format(name, world.database:sub(-8))
end

--- The connections. A table or key is named `own('n')`.
local KINDS = {
  {
    'pg',
    { 'kind = "postgres"', 'host = "127.0.0.1"', 'port = 54329', 'user = "querent"', 'password = "querent"' },
    begin = 'begin',
    database = true,
  },
  { 'lite', { 'kind = "sqlite"' }, begin = 'begin', file = true },
  {
    'my',
    {
      'kind = "mysql"',
      'host = "127.0.0.1"',
      'port = 33069',
      'database = "querent"',
      'user = "querent"',
      'password = "querent"',
    },
    begin = 'begin',
  },
  {
    'maria',
    {
      'kind = "mysql"',
      'host = "127.0.0.1"',
      'port = 33079',
      'database = "querent"',
      'user = "querent"',
      'password = "querent"',
    },
    begin = 'start transaction',
  },
  {
    'ora',
    {
      'kind = "oracle"',
      'host = "127.0.0.1"',
      'port = 15219',
      'database = "querent"',
      'user = "querent"',
      'password = "querent"',
    },
    begin = 'set transaction read write',
  },
}

local function add(kind)
  local lines = vim.list_extend({}, kind[2])
  if kind.database then
    table.insert(lines, ('database = "%s"'):format(world.database))
  elseif kind.file then
    table.insert(lines, ('database = "%s"'):format(world.file('kinds.db', '')))
  end
  world.add_lines(kind[1], lines)
end

local function number(text)
  return tonumber(text:match('\n%s*(%d+)'))
end

local tests = {}

for _, kind in ipairs(KINDS) do
  table.insert(tests, {
    kind[1] .. ' keeps and undoes changes with the commands of the plugin',
    function()
      add(kind)
      local name, t = kind[1], own('n')
      world.querent('run', name, ('create table %s (id int)'):format(t))
      local ok, problem = xpcall(function()
        local lines = { ('insert into %s values (1)'):format(t) }
        table.insert(lines, 1, kind.begin)
        local editor = world.with(name, table.concat(lines, ';\n') .. ';\n')
        for _, case in ipairs({ { 'commit', 'kept', 1 }, { 'rollback', 'undone', 1 } }) do
          editor:keys('g<CR>')
          editor:sees('transaction open')
          editor:is_done()
          editor:command('Querent ' .. case[1])
          editor:sees('the changes are ' .. case[2])
          editor:sees_no('transaction open')
          editor:sees('and its changes are ' .. case[2])
          equal(number(world.querent('run', name, 'select count(*) from ' .. t)), case[3], case[1])
        end
        -- The question when leaving takes the same way.
        editor:keys('g<CR>')
        editor:sees('transaction open')
        editor:is_done()
        editor:command('qa')
        editor:sees('Leave Neovim')
        editor:answers('c')
        assert(editor:has_ended())
        equal(number(world.querent('run', name, 'select count(*) from ' .. t)), 2, 'leaving')
      end, debug.traceback)
      world.querent('run', name, 'drop table ' .. t)
      world.querent('connection', 'remove', name, '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  })
end

local REDIS = {
  'kind = "redis"',
  'host = "127.0.0.1"',
  'port = 63799',
  'database = "13"',
  'password = "querent"',
}

return vim.list_extend(tests, {
  {
    'redis ends a transaction with exec and discard',
    function()
      world.add_lines('keys', REDIS)
      local key = own('n')
      local function value()
        return world.querent('run', 'keys', 'get ' .. key)
      end
      world.querent('run', 'keys', ('set %s before'):format(key))
      local editor = world.with('keys', ('multi\nset %s after\n'):format(key))
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('Querent rollback')
      editor:sees('the changes are undone')
      assert(value():find('before'), value())
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('Querent commit')
      editor:sees('the changes are kept')
      assert(value():find('after'), value())
      world.querent('run', 'keys', ('set %s before'):format(key))
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('qa')
      editor:sees('Leave Neovim')
      editor:answers('c')
      assert(editor:has_ended())
      assert(value():find('after'), value())
      world.querent('run', 'keys', 'del ' .. key)
      world.querent('connection', 'remove', 'keys', '--yes')
    end,
  },
  {
    'enter goes from a key of redis to its value',
    function()
      world.add_lines('keys', REDIS)
      local prefix = own('k')
      world.querent('run', 'keys', ('hset %s:user name Ada city London'):format(prefix))
      world.querent('run', 'keys', ('rpush "%s:to do" one two'):format(prefix))
      local editor = world.with('keys', ('scan 0 match %s:* count 10000\n'):format(prefix), { width = 120 })
      editor:keys('<CR>')
      editor:sees(prefix .. ':user')
      editor:sees('│ hash')
      editor:sees('│ list')
      editor:keys('<C-w>j')
      editor:sees('Enter its value')
      editor:keys('/user<CR><CR>')
      editor:sees(' name  │ Ada')
      equal(editor:result().sql, ('hgetall %s:user'):format(prefix))
      editor:keys('H/to do<CR><CR>')
      editor:sees(' one')
      equal(editor:result().sql, ('lrange "%s:to do" 0 4999'):format(prefix))
      world.querent('run', 'keys', ('del %s:user "%s:to do"'):format(prefix, prefix))
      world.querent('connection', 'remove', 'keys', '--yes')
    end,
  },
  {
    'mysql ends a transaction by itself and nobody says that it is undone',
    function()
      local my = KINDS[3]
      add(my)
      local t = own('a')
      world.querent('run', 'my', ('create table %s (id int)'):format(t))
      local editor = world.with(
        'my',
        ('begin;\ninsert into %s values (1);\ncreate table %s_b (id int);\n'):format(t, t)
      )
      editor:keys('Vj<CR>')
      editor:sees('1 row changed')
      editor:is_done()
      editor:keys('<C-w>j')
      editor:keys('gp')
      editor:sees('•')
      editor:keys('<C-w>k')
      editor:keys('3G<CR>')
      editor:sees_no('transaction open')
      editor:keys('<C-w>j')
      editor:keys('H')
      editor:sees('The transaction has ended.')
      editor:sees_no('undone')
      equal(number(world.querent('run', 'my', 'select count(*) from ' .. t)), 1)
      world.querent('run', 'my', ('drop table %s, %s_b'):format(t, t))
      world.querent('connection', 'remove', 'my', '--yes')
    end,
  },
  {
    'oracle shows packages, output, compile errors and cancels',
    function()
      add(KINDS[5])
      local x = world.database:sub(-8):upper()
      local package, table_name, broken = 'PK_' .. x, 'T_' .. x, 'BAD_' .. x
      world.querent('run', 'ora', ('create table %s (id number primary key, name varchar2(20))'):format(table_name))
      world.querent('run', 'ora', ("insert into %s values (1, 'Ada')"):format(table_name))
      world.querent(
        'run',
        'ora',
        ('create package %s as function twice(n number) return number; procedure hello(who varchar2); end;'):format(
          package
        )
      )
      world.querent(
        'run',
        'ora',
        ([[create package body %s as
          function twice(n number) return number is begin return 2 * n; end;
          procedure hello(who varchar2) is begin dbms_output.put_line('hello ' || who); end;
        end;]]):format(package)
      )
      local ok, problem = xpcall(function()
        local editor = world.with(
          'ora',
          table.concat({
            ("begin %s.hello('Ada'); end;"):format(package),
            '/',
            ('create procedure %s as begin nonsense(1); end;'):format(broken),
            '/',
            'begin loop null; end loop; end;',
            '/',
          }, '\n') .. '\n',
          { width = 120, height = 40 }
        )
        editor:keys('<CR>')
        editor:sees('OUTPUT: hello Ada')
        editor:keys('3G<CR>')
        editor:sees("identifier 'NONSENSE' must be declared")
        editor:sees("was saved, but can't run")
        editor:keys('5G<CR>')
        editor:sees('running')
        vim.wait(300)
        editor:keys('<C-c>')
        editor:sees('User requested cancel')
        editor:is_done()

        local function open(text)
          editor:until_true([[return vim.fn.search(..., 'w') > 0]], text)
          editor:keys('<CR>')
        end
        -- Other tests have tables in the same schema, so this may be below the edge of the window.
        local function lists(text)
          editor:until_true([[return vim.fn.search(..., 'nw') > 0]], text)
        end
        editor:command('Querent')
        editor:sees('ora Oracle')
        open('▸ ora Oracle')
        lists('▾ QUERENT')
        open('▸ functions')
        lists('TWICE')
        lists('HELLO')
        open('▸ types')
        editor:until_true([[return vim.fn.search(...) > 0]], '▾ types')
        editor:until_true([[return vim.fn.search(...) > 0]], package .. '\\>')
        editor:keys('d')
        editor:sees('PACKAGE BODY')
        editor:sees('return 2 * n')
        editor:lua([[vim.cmd.wincmd('t')]])
        editor:until_true([[return vim.fn.search(..., 'w') > 0]], '▸ ' .. table_name)
        editor:keys('r')
        editor:sees('│ Ada')
      end, debug.traceback)
      pcall(world.querent, 'run', 'ora', 'drop procedure ' .. broken)
      world.querent('run', 'ora', 'drop package ' .. package)
      world.querent('run', 'ora', 'drop table ' .. table_name)
      world.querent('connection', 'remove', 'ora', '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  },
  {
    'mariadb shows its tables, rows and definitions',
    function()
      add(KINDS[4])
      local t = own('m')
      world.querent('run', 'maria', ("create table %s (id int primary key, name varchar(20) comment 'full name')"):format(t))
      world.querent('run', 'maria', ("insert into %s values (1, 'Ada')"):format(t))
      local ok, problem = xpcall(function()
        local editor = world.with('maria', 'select sleep(30);\n', { width = 120, height = 60 })
        editor:keys('<CR>')
        editor:sees('running')
        vim.wait(300)
        editor:keys('<C-c>')
        editor:sees('cancelled')
        editor:is_done()
        editor:command('Querent')
        editor:sees('maria MySQL')
        editor:until_true([[return vim.fn.search(..., 'w') > 0]], '▸ maria')
        editor:keys('<CR>')
        editor:until_true([[return vim.fn.search(..., 'w') > 0]], '▸ ' .. t)
        editor:keys('<CR>')
        editor:sees('varchar(20)')
        editor:until_true([[return vim.fn.search(..., 'w') > 0]], '▾ ' .. t)
        editor:keys('r')
        editor:sees('│ Ada')
        editor:lua([[vim.cmd.wincmd('t')]])
        editor:until_true([[return vim.fn.search(..., 'w') > 0]], '▾ ' .. t)
        editor:keys('d')
        editor:sees('ENGINE=')
      end, debug.traceback)
      world.querent('run', 'maria', 'drop table ' .. t)
      world.querent('connection', 'remove', 'maria', '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  },
  {
    'redis says when exec has done nothing or a command in it has failed',
    function()
      world.add_lines('keys', REDIS)
      local key = own('w')
      for _, how in ipairs({ 'text', 'command', 'leaving' }) do
        world.querent('run', 'keys', ('set %s 1'):format(key))
        local editor = world.with('keys', ('watch %s\nmulti\nset %s 2\nexec\n'):format(key, key))
        editor:keys('V2j<CR>')
        editor:sees('transaction open')
        editor:is_done()
        world.querent('run', 'keys', ('set %s other'):format(key))
        if how == 'text' then
          editor:keys('<Esc>4G<CR>')
        elseif how == 'command' then
          editor:command('Querent commit')
        else
          editor:command('qa')
          editor:sees('Leave Neovim')
          editor:answers('c')
        end
        editor:sees('the transaction did nothing')
        assert(not editor:has_ended(), 'Neovim has ended')
        equal(editor:screen():find('are kept', 1, true), nil, how)
        world.close_all()
      end
      local editor = world.with('keys', ('multi\nincr %s\nset %s_b 1\n'):format(key, key))
      editor:keys('V2j<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('Querent commit')
      editor:sees('1 command of the transaction failed')
      editor:sees('not an integer')
      equal(editor:screen():find('are kept', 1, true), nil)
      world.querent('run', 'keys', ('del %s %s_b'):format(key, key))
      world.querent('connection', 'remove', 'keys', '--yes')
    end,
  },
  {
    'nobody claims to know what mysql has done before a truncate or a second begin',
    function()
      add(KINDS[3])
      local t = own('u')
      world.querent('run', 'my', ('create table %s (id int)'):format(t))
      world.querent('run', 'my', ('create table %s_b (id int)'):format(t))
      local ok, problem = xpcall(function()
        for _, last in ipairs({ ('truncate %s_b'):format(t), 'begin' }) do
          world.querent('run', 'my', ('insert into %s values (1)'):format(t))
          local port, arm = world.dropping_port(33069, { request = last })
          local lines = vim.deepcopy(KINDS[3][2])
          lines[3] = 'port = ' .. port
          table.insert(lines, 'tls = "disable"')
          world.add_lines('mydrop', lines)
          local editor = world.with('mydrop', ('begin;\ndelete from %s where id = 1;\n%s;\n'):format(t, last), { width = 120 })
          editor:keys('Vj<CR>')
          editor:sees('row')
          editor:sees('transaction open')
          editor:is_done()
          arm()
          editor:keys('<Esc>3G<CR>')
          if last ~= 'begin' then
            editor:sees('It deletes every row')
            editor:answers('y')
          end
          editor:sees('Nobody knows whether the changes of the transaction are kept')
          editor:sees('transaction lost')
          equal(editor:screen():find('undo', 1, true), nil, last)
          equal(number(world.querent('run', 'my', 'select count(*) from ' .. t)), 0, 'the server has kept it')
          world.close_all()
          world.querent('connection', 'remove', 'mydrop', '--yes')
        end
        -- The second `begin` arrives, and the end is only that of the second part.
        local editor = world.with('my', ('begin;\ninsert into %s values (5);\nbegin;\n'):format(t))
        editor:keys('V2j<CR>')
        editor:sees('transaction open')
        editor:is_done()
        editor:command('Querent rollback')
        editor:sees('the transaction is rolled back')
        equal(editor:screen():find('undone', 1, true), nil)
        equal(number(world.querent('run', 'my', 'select count(*) from ' .. t)), 1)
      end, debug.traceback)
      world.querent('run', 'my', ('drop table %s, %s_b'):format(t, t))
      world.querent('connection', 'remove', 'my', '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  },
  {
    'a deadlock in mysql loses the transaction',
    function()
      add(KINDS[3])
      local t = own('d')
      world.querent('run', 'my', ('create table %s (id int primary key, n int)'):format(t))
      world.querent('run', 'my', ('insert into %s values (1, 0), (2, 0)'):format(t))
      local ok, problem = xpcall(function()
        local editors = {}
        for index = 1, 2 do
          editors[index] = world.with(
            'my',
            ('begin;\nupdate %s set n = %d where id = %d;\nupdate %s set n = %d where id = %d;\n'):format(
              t, index, index, t, index, 3 - index
            )
          )
          editors[index]:keys('Vj<CR>')
          editors[index]:sees('1 row changed')
          editors[index]:is_done()
          editors[index]:keys('<Esc>')
        end
        editors[1]:keys('3G<CR>')
        editors[1]:sees('running')
        vim.wait(300)
        editors[2]:keys('3G<CR>')
        local victim
        vim.wait(30000, function()
          for _, editor in ipairs(editors) do
            victim = editor:screen():find('Deadlock found', 1, true) and editor or victim
          end
          return victim ~= nil
        end, 30)
        assert(victim, 'no deadlock')
        victim:sees('transaction lost')
        victim:sees('The transaction was lost, its changes are undone.')
        for _, editor in ipairs(editors) do
          editor:is_done()
          if editor ~= victim then
            editor:command('Querent rollback')
            editor:sees('the changes are undone')
          end
        end
        world.close_all()
      end, debug.traceback)
      world.querent('run', 'my', 'drop table ' .. t)
      world.querent('connection', 'remove', 'my', '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  },
  {
    'an error that makes sqlite roll back loses the transaction',
    function()
      add(KINDS[2])
      world.querent('run', 'lite', 'create table t (id int primary key)')
      world.querent('run', 'lite', 'insert into t values (1)')
      local editor = world.with('lite', 'begin;\ninsert into t values (2);\ninsert or rollback into t values (1);\n')
      editor:keys('Vj<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:keys('<Esc>3G<CR>')
      editor:sees('transaction lost')
      editor:sees('The transaction was lost, its changes are undone.')
      equal(number(world.querent('run', 'lite', 'select count(*) from t')), 1)
      world.querent('connection', 'remove', 'lite', '--yes')
    end,
  },
  {
    'a commit that oracle refuses ends the transaction and nothing is called kept',
    function()
      add(KINDS[5])
      local t = own('o')
      world.querent('run', 'ora', ('create table %s (id number unique deferrable initially deferred)'):format(t))
      local ok, problem = xpcall(function()
        local editor = world.with(
          'ora',
          ('set transaction read write;\ninsert into %s values (1);\ninsert into %s values (1);\ncommit;\n'):format(t, t),
          { width = 120 }
        )
        editor:keys('V2j<CR>')
        editor:sees('transaction open')
        editor:is_done()
        editor:keys('<Esc>4G<CR>')
        editor:sees('ORA-02091')
        editor:sees('The transaction has ended with this error.')
        equal(editor:screen():find('kept', 1, true), nil)
        equal(editor:screen():find('transaction lost', 1, true), nil)
        equal(number(world.querent('run', 'ora', 'select count(*) from ' .. t)), 0)
      end, debug.traceback)
      world.querent('run', 'ora', 'drop table ' .. t)
      world.querent('connection', 'remove', 'ora', '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  },
})
