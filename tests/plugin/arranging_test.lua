--- Sorting and filtering a result: what one sees, and that nothing is lost on the way.
local world = require('world')
local equal = world.equal

--- Lets keys that are typed ahead wait for the new rows, however busy the computer is.
local function types_ahead(editor)
  editor:lua([[require('querent.arrange').HOLD = 60000]])
end

--- A Neovim with the cursor in the result of a statement. `waits_for` is a hint of the first line that
--- has to be there first: the one for changing values comes a moment after the rows. `looks_around` is
--- for who goes on in the old rows while the new ones are on their way.
local function rows_of(sql, options)
  options = options or {}
  local editor = world.with(options.connection or 'shop', sql .. '\n', options)
  if not options.looks_around then
    types_ahead(editor)
  end
  editor:keys('<CR>')
  editor:sees('row 1 ')
  editor:is_done()
  editor:keys('<C-w>j')
  editor:sees(options.waits_for or 'i change')
  return editor
end

--- Waits until a column has these values in its first rows.
local function shows(editor, column, wanted)
  local got
  local ok = vim.wait(60000, function()
    got = editor:lua(
      [[
        local column, count = ...
        local window = require('querent.results').window()
        local lines = vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(window), 2, 2 + count, false)
        return vim.tbl_map(function(line)
          return vim.trim(vim.split(line, '│')[column] or '')
        end, lines)
      ]],
      column,
      #wanted
    )
    return vim.deep_equal(got, wanted)
  end, 20)
  if not ok then
    error(('the rows are %s, not %s'):format(vim.inspect(got), vim.inspect(wanted)), 2)
  end
end

--- Opens the line for the condition and waits for it.
local function opens_line(editor)
  editor:keys('f')
  editor:until_true([[return vim.api.nvim_get_mode().mode == 'i']])
end

--- Writes a condition into the line in place of what is there, and applies it.
local function filters(editor, condition)
  opens_line(editor)
  editor:keys('<C-u>' .. condition .. '<CR>')
end

--- The line of the screen with the condition and what else one sees.
local function first_line(editor)
  return editor:lua([[
    local window = require('querent.results').window()
    return vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(window), 0, 1, false)[1]
  ]])
end

--- The column of the letter under the cursor, from 0.
local function letter(editor)
  return editor:lua('return vim.api.nvim_win_get_cursor(0)[2]')
end

local function sql(statement)
  return (world.querent('run', 'shop', statement):gsub('^[^\n]*\n', ''):gsub('\n+$', ''))
end

local NUMBERS = "select * from (values (10, 'b'), (9, 'A'), (100, 'c'), (null, 'a')) as t (n, name);"

local tests = {
  {
    'a key sorts up and down and as it was',
    function()
      local editor = rows_of(NUMBERS, { waits_for = 'S sort' })
      shows(editor, 1, { '10', '9', '100', '<null>' })
      editor:keys('S')
      editor:sees(' n ↑ ')
      editor:sees('4 rows · sorted by n ↑')
      shows(editor, 1, { '9', '10', '100', '<null>' })
      editor:keys('S')
      editor:sees(' n ↓ ')
      shows(editor, 1, { '<null>', '100', '10', '9' })
      editor:keys('S')
      editor:sees_no('sorted by')
      shows(editor, 1, { '10', '9', '100', '<null>' })
      -- Another column begins with up, and small and capital letters stand together.
      editor:keys('SS<Tab>S')
      editor:sees('sorted by name ↑')
      editor:sees_no(' n ↓')
      shows(editor, 2, { 'a', 'A', 'b', 'c' })
      equal(editor:result().sql, NUMBERS:sub(1, -2), 'the statement of the tab')
      -- A double click on a value still shows all of it.
      editor:click('│ c', 2, 2)
      editor:sees('q closes')
    end,
  },
  {
    'a click on a name sorts also while somebody types in the file',
    function()
      local editor = rows_of(NUMBERS, { waits_for = 'S sort' })
      editor:click('n │ name', 4)
      editor:sees('sorted by name ↑')
      shows(editor, 2, { 'a', 'A', 'b', 'c' })
      -- The second click is a click and no double click, which would open a value.
      editor:click('n │ name', 4)
      editor:click('n │ name', 4)
      editor:sees_no('sorted by')
      editor:sees_no('q closes')
      editor:keys('<C-w>k')
      editor:keys('A -- more')
      editor:sees('-- more')
      editor:click('n │ name', 4)
      editor:sees('sorted by name ↑')
      editor:sees_no('-- INSERT --')
      -- Letters are keys there again.
      editor:keys('S')
      editor:sees('sorted by name ↓')
      shows(editor, 2, { 'c', 'b', 'A', 'a' })
    end,
  },
  {
    'the database sorts rows of which not all are here',
    function()
      local editor = rows_of('select * from orders order by id;', { setup = { max_rows = 5 }, width = 120 })
      editor:sees('first 5 rows')
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      shows(editor, 1, { '120', '119', '118' })
      editor:sees('first 5 rows')
      editor:keys('M')
      editor:sees(' 120 rows · sorted by id ↓')
      shows(editor, 1, { '120', '119', '118' })
      -- Now all of them are here.
      editor:keys('S')
      editor:sees_no('sorted by')
      shows(editor, 1, { '1', '2', '3' })
    end,
  },
  {
    'a filter begins with the value under the cursor and another one goes on from it',
    function()
      local editor = rows_of('select * from orders;')
      opens_line(editor)
      editor:sees(' where id = 1 ')
      editor:keys('0<CR>')
      editor:sees(' 1 of 120 rows · where id = 10')
      shows(editor, 1, { '10' })
      opens_line(editor)
      editor:keys(' or id = 12<CR>')
      editor:sees(' 2 of 120 rows · where id = 10 or id = 12')
      editor:keys('j')
      editor:sees('row 2 ')
      -- An empty line takes it away, and the cursor stays on its row.
      filters(editor, '')
      editor:sees(' 120 rows')
      editor:sees('row 12 ')
      -- Esc leaves everything as it was.
      opens_line(editor)
      editor:sees(' where id = 12 ')
      editor:keys('345')
      editor:sees('12345')
      editor:keys('<Esc>')
      editor:sees_no('12345')
      editor:sees(' 120 rows')
      editor:sees('row 12 ')
    end,
  },
  {
    'what is typed right behind a key lands where it belongs',
    function()
      local editor = rows_of('select * from orders;')
      editor:keys('SSf0 or id = 5 or id = 120<CR>')
      editor:sees(' 2 of 120 rows · where id = 1200 or id = 5 or id = 120 · ')
      shows(editor, 1, { '120', '5' })
      -- A paste with several lines is one condition.
      opens_line(editor)
      editor:keys('<C-u>\27[200~id = 7\r  or id = 8 -- two\r\27[201~')
      editor:sees('id = 7↵  or id = 8 -- two')
      editor:keys('<CR>')
      shows(editor, 1, { '8', '7' })
      equal(sql('select count(*) from orders'), '120', 'nothing was a key of the rows')
    end,
  },
  {
    'an error of a condition stands below the names and the old rows stay',
    function()
      local editor = rows_of('select * from orders;')
      filters(editor, 'price > 3 and nme = 1')
      editor:sees('column "nme" does not exist')
      editor:sees('price > 3 and nme = 1')
      editor:sees(' │ customer_id │ ')
      equal(letter(editor), 14, 'the cursor is where the error is')
      -- What was typed meanwhile was for the rows. After a pause it is for the line.
      vim.wait(400)
      editor:keys('<Right><Right><Right><BS><BS><BS>id')
      editor:sees('price > 3 and id = 1')
      editor:sees_no('does not exist')
      editor:keys('<CR>')
      editor:sees(' 0 of 120 rows · where price > 3 and id = 1')
      filters(editor, 'price > 3 and (id = 7')
      editor:sees('this `(` has no `)`')
      editor:keys('<Esc>')
      editor:sees(' 0 of 120 rows · where price > 3 and id = 1')
    end,
  },
  {
    'the columns of the result are completed and each has a name of its own',
    function()
      local editor = rows_of('select id, customer_id as id, 2 * id from orders;')
      opens_line(editor)
      editor:keys('<C-u>')
      editor:type('id_')
      editor:sees('id_2')
      editor:keys('<Tab>')
      editor:sees(' where id_2')
      editor:keys(' = 1 and column_3 < 20<CR>')
      editor:sees(' 3 of 120 rows · where id_2 = 1 and column_3 < 20')
      shows(editor, 1, { '3', '6', '9' })
      opens_line(editor)
      editor:keys('<C-u>')
      editor:type('cust')
      vim.wait(300)
      editor:keys('<Esc>')
      editor:sees('3 of 120 rows')
    end,
  },
  {
    'changes that are not saved bring a question and a condition waits for its answer',
    function()
      local editor = rows_of('select * from orders;')
      editor:keys('<Tab><Tab>s')
      editor:sees('takes it')
      editor:keys('77<CR>')
      editor:sees('1 changed, not saved')
      editor:keys('S')
      editor:sees('Sort the rows')
      editor:answers('<Esc>')
      editor:sees_no('Sort the rows')
      editor:sees('*77')
      filters(editor, 'id < 4')
      editor:sees('Filter the rows')
      editor:answers('<Esc>')
      editor:sees_no('Filter the rows')
      editor:sees('1 changed, not saved')
      opens_line(editor)
      editor:sees(' where id < 4 ')
      editor:keys('<CR>')
      editor:sees('Filter the rows')
      editor:answers('d')
      editor:sees(' 3 of 120 rows · where id < 4')
      editor:sees_no('*77')
      equal(sql('select price from orders where id = 1'), '1.50')
    end,
  },
  {
    'rows are changed and saved as before and keep their filter and their order',
    function()
      world.querent('run', 'shop', 'drop table if exists p')
      world.querent('run', 'shop', 'create table p (id int primary key, name text)')
      world.querent('run', 'shop', "insert into p select g, 'name ' || g from generate_series(1, 9) g")
      local editor = rows_of('select * from p;')
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      editor:sees('i change')
      filters(editor, 'id > 6')
      editor:sees('3 of 9 rows · where id > 6')
      shows(editor, 1, { '9', '8', '7' })
      editor:sees('i change')
      editor:keys('j<Tab>s')
      editor:sees('takes it')
      editor:keys('eight<CR>')
      editor:sees('1 changed, not saved')
      editor:keys('jdd')
      editor:sees('1 deleted, not saved')
      editor:keys('<C-s>')
      editor:sees("set name = 'eight' where id = 8")
      editor:answers('y')
      editor:sees('2 rows saved')
      editor:sees(' 2 of 8 rows · where id > 6')
      shows(editor, 1, { '9', '8' })
      equal(sql('select count(*), max(name) from p where id > 6'), '2\tname 9')
      equal(sql('select name from p where id = 8'), 'eight')
      -- The same condition once more gets what others have changed meanwhile.
      sql("insert into p values (10, 'ten')")
      opens_line(editor)
      editor:sees(' where id > 6 ')
      editor:keys('<CR>')
      shows(editor, 1, { '10', '9', '8' })
      editor:sees(' 3 of 8 rows · where id > 6')
    end,
  },
  {
    'a new run of the file begins without both and the history has only what was typed',
    function()
      local env, home = world.fresh_home()
      local editor = rows_of('select * from orders;', { env = env })
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      filters(editor, 'id < 4')
      editor:sees('3 of 120 rows')
      editor:keys('<C-w>k')
      editor:keys('<CR>')
      editor:sees(' 120 rows')
      editor:sees_no('sorted by')
      editor:sees_no(' id ↓')
      editor:is_done()
      shows(editor, 1, { '1', '2', '3' })
      equal(editor:lua([[return #require('querent.buffers').current_session().tabs]]), 1, 'tabs')
      local history = {}
      for _, line in ipairs(vim.fn.readfile(home .. '/history/shop.jsonl')) do
        table.insert(history, line ~= '' and vim.json.decode(line).sql or nil)
      end
      equal(history, { 'select * from orders', 'select * from orders' })
    end,
  },
  {
    'while the database filters the old rows stay and it can be cancelled',
    function()
      local editor = rows_of('select * from orders;', { looks_around = true })
      filters(editor, 'pg_sleep(1) is not null')
      editor:sees('filtering…  Ctrl-C cancels it')
      world.until_it_runs('select * from (')
      shows(editor, 1, { '1', '2', '3' })
      editor:keys('jj')
      editor:sees('row 3 ')
      editor:keys('S')
      editor:sees('these rows are just being filtered')
      editor:keys('<C-c>')
      editor:sees('cancelled. These are the rows of before')
      editor:sees(' 120 rows')
      editor:sees('row 3 ')
      editor:is_done()
      -- What was typed is there again.
      opens_line(editor)
      editor:sees(' where pg_sleep(1) is not null ')
      editor:keys('<CR>')
      world.until_it_runs('select * from (')
      -- It would take two minutes, and nobody waits for it any more.
      editor:command('Querent close')
      editor:is_done()
      editor:sees_no('running')
      editor:sees_no('cancelled')
      editor:sees_no('where pg_sleep')
    end,
  },
  {
    'who has waited for the rows can sort and filter again the moment they come',
    function()
      local editor = rows_of('select * from orders;', { looks_around = true })
      -- It takes longer than a key is held back, and the row under the cursor isn't among them.
      filters(editor, 'id > 7 and id < 10 and pg_sleep(0.4) is not null')
      editor:sees(' 2 of 120 rows · where id > 7')
      editor:keys('S')
      editor:sees('by id ↑')
      editor:is_done()
      filters(editor, 'id > 17 and id < 20 and pg_sleep(0.4) is not null')
      editor:sees(' 2 of 120 rows · where id > 17')
      editor:click('id ↑ │', 1)
      editor:sees('by id ↓')
      shows(editor, 1, { '19', '18' })
      editor:is_done()
      filters(editor, 'id > 27 and id < 30 and pg_sleep(0.4) is not null')
      editor:sees(' 2 of 120 rows · where id > 27')
      filters(editor, 'id < 3')
      editor:sees(' 2 of 120 rows · where id < 3')
      shows(editor, 1, { '2', '1' })
      editor:sees_no('not saved')
      -- Only the very first key. In the middle of a word it is a letter.
      local mode = editor:lua([[
        require('querent.util').swallow(nil, function(typed)
          return typed == 'S'
        end)
        vim.api.nvim_feedkeys('iSmith', 'tx', false)
        return vim.api.nvim_get_mode().mode
      ]])
      equal(mode, 'n')
      editor:sees('by id ↓')
      editor:sees_no('not saved')
    end,
  },
  {
    'the rows of a table from the list are sorted and filtered as a whole',
    function()
      local editor = world.editor({ setup = { max_rows = 5 }, width = 130 })
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:lua([[vim.fn.search('shop Post')]])
      editor:keys('<CR>')
      editor:sees('▸ orders')
      editor:lua([[vim.fn.search('▸ orders')]])
      editor:keys('r')
      editor:sees('first 5 rows')
      editor:keys('<C-w>b')
      editor:sees('i change')
      types_ahead(editor)
      editor:keys('SS')
      shows(editor, 1, { '120', '119', '118', '117', '116' })
      filters(editor, 'id % 50 = 0')
      editor:sees(' 2 rows · where id % 50 = 0')
      shows(editor, 1, { '100', '50' })
    end,
  },
  {
    'what may write is sorted here and never runs again for a filter',
    function()
      world.querent('run', 'shop', 'drop table if exists p')
      world.querent('run', 'shop', 'create table p (id int primary key, times int)')
      world.querent('run', 'shop', 'insert into p select g, 0 from generate_series(1, 3) g')
      local editor = rows_of('update p set times = times + 1 where id > 0 returning *;', { waits_for = 'S sort' })
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      shows(editor, 1, { '3', '2', '1' })
      -- And what is typed behind the key goes nowhere.
      editor:keys('fdd')
      editor:sees('only a query can have a condition')
      editor:sees_no('deleted')
      equal(sql('select distinct times from p'), '1')
    end,
  },
  {
    'tabs of the same statement are sorted and filtered one by one',
    function()
      local editor = rows_of('select * from orders;')
      editor:keys('gp')
      editor:sees('• orders')
      editor:keys('<C-w>k')
      editor:keys('<CR>')
      editor:sees('2 orders')
      editor:is_done()
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      editor:keys('H')
      editor:sees_no('sorted by')
      shows(editor, 1, { '1', '2' })
      editor:sees('f filter')
      filters(editor, 'id = 3')
      editor:sees(' 1 of 120 rows · where id = 3')
      editor:sees('1 • orders')
      editor:keys('L')
      editor:sees('sorted by id ↓')
      shows(editor, 1, { '120', '119' })
    end,
  },
  {
    'rows that the engine has no room for are read again and after its end they are not',
    function()
      local editor = rows_of('select * from orders;')
      editor:lua([[
        local tab = require('querent.buffers').current_session().current
        require('querent.client').send('querent/release', { result = tab.id }, {}, function()
          _G.is_released = true
        end)
      ]])
      editor:until_true('return _G.is_released == true')
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      shows(editor, 1, { '120', '119' })
      editor:is_done()
      world.kill_engine()
      editor:until_true([[return require('querent.buffers').current_session().current.gone == true]])
      editor:keys('S')
      editor:sees('the engine doesn\'t have these rows any more')
      shows(editor, 1, { '120', '119' })
      editor:keys('fdd')
      editor:sees('the engine doesn\'t have these rows any more')
      editor:sees_no('deleted')
    end,
  },
  {
    'rows without any column are only counted',
    function()
      local editor = world.with('shop', 'select from orders;\n')
      editor:keys('<CR>')
      editor:sees('120 rows')
      editor:sees('done')
      editor:is_done()
      editor:keys('<C-w>jS')
      editor:sees('there are no rows here')
      equal(editor:lua('return vim.v.errmsg'), '')
    end,
  },
  {
    'rows of the connection from before are neither sorted nor filtered with the new one',
    function()
      local editor = rows_of('select * from orders;')
      editor:keys('<C-w>k')
      editor:command('Querent connect live')
      editor:sees('!live')
      editor:keys('<C-w>jS')
      editor:sees('these rows are from shop, but the file has the connection live now')
      shows(editor, 1, { '1', '2' })
      editor:keys('<C-w>k')
      editor:command('Querent connect shop')
      editor:sees_no('!live')
      -- The engine has forgotten them with their session.
      editor:keys('<C-w>jf')
      editor:sees('the engine doesn\'t have these rows any more')
      editor:sees(' 120 rows')
    end,
  },
  {
    'the hints and the condition in the first line do what their keys do',
    function()
      local editor = rows_of('select * from orders;')
      editor:keys('3j')
      editor:sees('row 4 ')
      editor:click('f filter')
      editor:sees('Enter filters')
      editor:sees(' where id = 4 ')
      editor:keys('<CR>')
      editor:sees(' 1 of 120 rows · where id = 4')
      editor:click('where id = 4', 3)
      editor:sees('Enter filters')
      editor:keys(' or id = 5<CR>')
      editor:sees(' 2 of 120 rows · where id = 4 or id = 5')
      editor:keys('<Tab>')
      editor:sees('· customer_id')
      editor:click('S sort')
      editor:sees('sorted by customer_id ↑')
      shows(editor, 1, { '4', '5' })
    end,
  },
  {
    'a narrow window shows less of a condition but always how to cancel and how to save',
    function()
      local editor = rows_of('select * from orders;', { width = 80, looks_around = true })
      local condition = 'id < 50 and price > 0 and customer_id in (1, 2, 3) and detail is not null'
      filters(editor, condition)
      editor:sees('49 of 120 rows · where id < 50 and price > 0')
      assert(not first_line(editor):find('is not null', 1, true), first_line(editor))
      assert(vim.fn.strdisplaywidth(first_line(editor)) <= 80, first_line(editor))
      editor:keys('<Tab><Tab>s')
      editor:sees('takes it')
      editor:keys('77<CR>')
      editor:sees('1 changed, not saved    Ctrl-S saves')
      editor:keys('u')
      editor:sees_no('not saved')
      filters(editor, condition .. ' and pg_sleep(1) is not null')
      editor:sees('filtering…  Ctrl-C cancels it')
      editor:keys('<C-c>')
      editor:sees('cancelled. These are the rows of before')
    end,
  },
}

--- The other databases with SQL. Null comes first but in Oracle.
local KINDS = {
  {
    name = 'my',
    title = 'mysql',
    lines = { 'kind = "mysql"', 'host = "127.0.0.1"', 'port = 33069', 'database = "querent"', 'user = "querent"', 'password = "querent"' },
    error = 'Unknown column \'nme\'',
  },
  {
    name = 'maria',
    title = 'mariadb',
    lines = { 'kind = "mysql"', 'host = "127.0.0.1"', 'port = 33079', 'database = "querent"', 'user = "querent"', 'password = "querent"' },
    error = 'Unknown column \'nme\'',
  },
  {
    name = 'ora',
    title = 'oracle',
    lines = { 'kind = "oracle"', 'host = "127.0.0.1"', 'port = 15219', 'database = "querent"', 'user = "querent"', 'password = "querent"' },
    error = '"NME": invalid identifier',
    null_is_last = true,
  },
  { name = 'lite', title = 'sqlite', lines = { 'kind = "sqlite"' }, is_file = true, error = 'no such column: nme' },
}

for _, kind in ipairs(KINDS) do
  table.insert(tests, {
    'the database and the engine agree about a statement with two equal names in ' .. kind.title,
    function()
      local lines = vim.list_extend({}, kind.lines)
      if kind.is_file then
        table.insert(lines, ('database = "%s"'):format(world.file('arranged.db', '')))
      end
      world.add_lines(kind.name, lines)
      local t = 'arranged_' .. world.database:sub(-8)
      local function run(statement)
        return world.querent('run', kind.name, statement)
      end
      run(('create table %s (id int primary key, name varchar(20), price decimal(8,2))'):format(t))
      local ok, problem = xpcall(function()
        for id, values in ipairs({ "'berta', 10", "'Ada', 9.5", 'null, null', "'Çelik', 100" }) do
          run(('insert into %s values (%d, %s)'):format(t, id, values))
        end
        local editor = rows_of(('with a as (select * from %s)\nselect a.*, a.name, price * 2 from a -- all\n;'):format(t), {
          connection = kind.name,
          setup = { max_rows = 3 },
          waits_for = 'S sort',
        })
        editor:sees('first 3 rows')
        editor:keys('<Tab>S')
        local order = kind.null_is_last and { 'Ada', 'berta', 'Çelik' } or { '<null>', 'Ada', 'berta' }
        shows(editor, 2, order)
        editor:sees('first 3 rows')
        filters(editor, 'nme = 1')
        editor:sees(kind.error)
        editor:sees(' where nme = 1 ')
        vim.wait(400)
        editor:keys('<C-u>name_2 = \'Ada\' or price > 9.5<CR>')
        editor:sees_no(kind.error)
        editor:sees(' 3 rows · where name_2 = \'Ada\' or price > 9.5')
        shows(editor, 2, { 'Ada', 'berta', 'Çelik' })
        -- All are here now, so this is up to the engine.
        editor:keys('S')
        shows(editor, 2, { 'Çelik', 'berta', 'Ada' })
      end, debug.traceback)
      run('drop table ' .. t)
      world.querent('connection', 'remove', kind.name, '--yes')
      if not ok then
        error(problem, 0)
      end
    end,
  })
end

table.insert(tests, {
  'the fields of a hash are sorted in redis and there is no filter',
  function()
    world.add_lines('keys', {
      'kind = "redis"',
      'host = "127.0.0.1"',
      'port = 63799',
      'database = "13"',
      'password = "querent"',
    })
    local key = 'arranged_' .. world.database:sub(-8)
    world.querent('run', 'keys', ('hset %s b 10 a 9 c 100'):format(key))
    local editor = rows_of('hgetall ' .. key, { connection = 'keys', waits_for = 'S sort' })
    editor:sees_no('f filter')
    editor:keys('<Tab>S')
    shows(editor, 2, { '9', '10', '100' })
    editor:keys('fdd')
    editor:sees('Redis knows no conditions')
    editor:sees_no('deleted')
    world.querent('run', 'keys', 'del ' .. key)
    world.querent('connection', 'remove', 'keys', '--yes')
  end,
})

return tests
