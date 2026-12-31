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
      editor:keys('p')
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
})
