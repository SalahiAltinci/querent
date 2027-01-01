--- Following foreign keys from a value of a result, and the way back.
local world = require('world')
local equal = world.equal

--- Waits for the rows that a key has asked for, and until the next key can ask for others.
local function gets(editor, text)
  editor:sees(text)
  editor:is_done()
end

--- A Neovim with the cursor in the result of a statement.
local function result_of(sql, options)
  options = options or {}
  local editor = world.with(options.connection or 'shop', sql .. ';\n', options)
  editor:keys('<CR>')
  gets(editor, 'row 1 ')
  editor:keys('<C-w>j')
  return editor
end

--- The statements of the tabs, and which of them is on the screen.
local function tabs(editor)
  return editor:lua([[
    local session = require('querent.buffers').current_session()
    local found = {}
    for _, tab in ipairs(session.tabs) do
      table.insert(found, (tab == session.current and '*' or '') .. tab.sql)
    end
    return found
  ]])
end

local function place(editor)
  return editor:lua([[
    local place = require('querent.results').place()
    return { place.row, place.column }
  ]])
end

local function history(editor)
  return editor:lua([[
    return vim.tbl_map(function(entry)
      return entry.sql
    end, require('querent.memory').records('history/shop'))
  ]])
end

local ORDERS = 'select * from orders order by id'

local tests = {
  {
    'gd on a foreign key opens the row that it points to next to this one',
    function()
      local editor = world.with('shop', ORDERS .. ';\nselect 1 as one;\n', { width = 110 })
      editor:type('<CR>')
      gets(editor, 'row 1 ')
      editor:type('j<CR>')
      gets(editor, '1 row ')
      editor:type('<C-w>jH')
      editor:sees('120 rows')
      editor:sees('Enter whole value')
      editor:type('j<Tab>')
      editor:sees('gd goes to customers')
      editor:type('<Tab>')
      editor:sees('Enter whole value')
      editor:type('<S-Tab>')
      editor:sees('gd goes to customers')
      editor:type('gd')
      editor:sees('customers id = 3')
      editor:sees('Åsa')
      editor:sees('Querent: select * from public.customers where id = 3')
      editor:sees('Backspace back')
      equal(tabs(editor), { ORDERS, '*select * from public.customers where id = 3', 'select 1 as one' })
      -- They stand for that table.
      editor:sees('i change')
      editor:type('<BS>')
      editor:sees('120 rows')
      equal(place(editor), { 2, 2 }, 'the cursor is where it was')
      equal(tabs(editor), { '*' .. ORDERS, 'select * from public.customers where id = 3', 'select 1 as one' })
      equal(history(editor), { ORDERS, 'select 1 as one' }, 'nobody has typed the other one')
      editor:sees('gd goes to customers')
      editor:click('gd goes to customers')
      editor:sees('customers id = 3')
      editor:sees('Backspace back')
    end,
  },
  {
    'in selected rows, K and gd are about the one under the cursor',
    function()
      local editor = result_of(ORDERS, { width = 110 })
      editor:type('<Tab>VjjK')
      editor:sees('Row 3 of 120')
      editor:type('qVkgd')
      editor:sees('customers id = 3')
      equal(editor:lua('return vim.fn.mode()'), 'n')
    end,
  },
  {
    'gd on a primary key lists the tables that point there',
    function()
      world.querent('run', 'shop', 'create schema crm')
      world.querent('run', 'shop', [[create table crm."Notes" (id int primary key, about int references customers, by_whom int references customers)]])
      world.querent('run', 'shop', 'insert into crm."Notes" values (1, 1, 2), (2, 1, 1)')
      local editor = result_of('select id as number, name from customers order by id')
      editor:type('gd')
      editor:sees('Rows that belong to this id')
      editor:sees('← orders.customer_id')
      editor:sees('← crm.Notes.about')
      editor:sees('← crm.Notes.by_whom')
      editor:sees_no('public.orders')
      editor:type('whom<CR>')
      gets(editor, '1 row ')
      equal(tabs(editor)[2], '*select * from crm."Notes" where by_whom = 1')
      editor:type('<BS>gdorders<CR>')
      editor:sees('40 rows')
      equal(tabs(editor)[2], '*select * from public.orders where customer_id = 1')
      editor:type('<C-o>')
      editor:sees('3 rows')
      editor:type('gd<Esc>')
      editor:sees_no('Rows that belong')
      equal(#tabs(editor), 3)
      world.querent('run', 'shop', 'drop schema crm cascade')
    end,
  },
  {
    'gd says in a sentence why it leads nowhere',
    function()
      world.querent('run', 'shop', 'create table offices (country text, city text, primary key (country, city))')
      world.querent('run', 'shop', 'create table visits (id int primary key, country text, town text, foreign key (country, town) references offices)')
      world.querent('run', 'shop', "insert into offices values ('se', 'Malmö')")
      world.querent('run', 'shop', "insert into visits values (1, 'se', 'Malmö'), (2, 'se', null)")
      local editor = result_of('select price, price + 1 as more from orders order by id')
      editor:type('gd')
      editor:sees('`price` has no foreign key, and none points to it')
      editor:type('<Tab>gd')
      editor:sees('this value is calculated')
      editor = result_of('select country from visits')
      editor:type('gd')
      editor:sees('this key has more than one column. Add `town` to the statement')
      editor = result_of('select town as where_to, country from visits order by id')
      editor:type('jgd')
      editor:sees('this value is null, so it points to nothing')
      editor:type('kgd')
      editor:sees('1 row ')
      equal(tabs(editor)[2], "*select * from public.offices where country = 'se' and city = 'Malmö'")
      editor = result_of('select * from cheap')
      editor:type('gd')
      editor:sees('`cheap` is a view, and only tables have foreign keys')
      world.querent('run', 'shop', 'drop table visits, offices')
    end,
  },
  {
    'a value that is typed and not saved can be followed too',
    function()
      local editor = result_of(ORDERS)
      editor:sees('i change')
      editor:type('<Tab>s3<CR>gd')
      gets(editor, 'Åsa')
      editor:type('<BS>')
      editor:sees('1 changed, not saved')
      editor:type('o<Tab>1<CR>')
      editor:sees('1 new')
      editor:type('gd')
      editor:sees('Ada')
      editor:sees('i change')
      -- A new row has no key before the database has given it one.
      editor:type('o')
      editor:sees('Esc Esc takes it')
      editor:type('<Esc>')
      editor:sees('Enter or Esc takes it')
      editor:type('<Esc>')
      editor:sees('1 new, not saved')
      editor:type('gd')
      editor:sees("this value isn't there yet")
    end,
  },
  {
    'what is typed right behind gd counts for the rows that come',
    function()
      local editor = result_of(ORDERS, { height = 34 })
      editor:sees('i change')
      editor:type('<Tab>gdK')
      editor:sees('╭ Row 1 of 1 · customers')
      gets(editor, '│ name  │ Grace')
      -- In the window with one row it works too.
      editor:type('gd')
      editor:sees('40 rows')
      editor:sees_no('╭ Row')
      equal(tabs(editor)[3], '*select * from public.orders where customer_id = 2')
    end,
  },
  {
    'gd goes to rows that are open and changed without a question',
    function()
      local editor = result_of(ORDERS)
      editor:type('<Tab>gd')
      gets(editor, 'Grace')
      editor:sees('i change')
      editor:type('<Tab>sHopper<CR>')
      editor:sees('1 changed')
      editor:type('<BS>')
      editor:sees('120 rows')
      -- From another row that points there.
      editor:type('3jgd')
      editor:sees("these rows are open already, with changes that aren't saved")
      editor:sees('Hopper')
      equal(#tabs(editor), 2)
      editor:type('<BS>')
      editor:sees('120 rows')
      equal(place(editor), { 4, 2 })
      -- From the window with one row too, which goes.
      editor:type('K')
      editor:sees('╭ Row 4 of 120')
      editor:type('gd')
      editor:sees('Hopper')
      editor:sees_no('╭ Row')
      equal(#tabs(editor), 2)
    end,
  },
  {
    'gd and a plan do nothing once the connection or the engine is another one',
    function()
      world.add_connection('changing')
      local editor = result_of(ORDERS, { connection = 'changing' })
      editor:sees('i change')
      world.edit_connection('changing', 'production = true')
      for _, keys in ipairs({ '<Tab>gd', ':Querent explain<CR>' }) do
        editor:type(keys)
        editor:sees('has been changed since')
        editor:is_done()
        equal(#tabs(editor), 1)
        editor:lua([[require('querent.util').clear_message()]])
        editor:sees_no('has been changed since')
      end
      world.edit_connection('changing')
      -- The next engine gives the same number to the rows of another statement.
      editor = world.with('shop', ORDERS .. ';\nselect * from customers;\n')
      editor:type('<CR>')
      gets(editor, '120 rows')
      world.kill_engine()
      editor:until_true("return require('querent.buffers').current_session().tabs[1].gone == true")
      editor:type('2G<CR>')
      gets(editor, '3 rows')
      editor:type('<C-w>jH')
      editor:sees('120 rows')
      for _, keys in ipairs({ '<Tab>gd', ':Querent explain<CR>' }) do
        editor:type(keys)
        editor:sees('what it knew about these rows')
        editor:is_done()
        equal(#tabs(editor), 2)
        editor:lua([[require('querent.util').clear_message()]])
        editor:sees_no('what it knew about these rows')
      end
    end,
  },
  {
    'the way back leads to the same place on the screen',
    function()
      local editor = result_of(ORDERS)
      local is_same = [[return vim.fn.line('w0', require('querent.results').window()) == 50]]
      editor:type('<Tab>50Gzt')
      editor:sees('row 50 ')
      editor:until_true(is_same)
      editor:type('gd')
      gets(editor, '1 row ')
      editor:type('<BS>')
      editor:sees('row 50 ')
      editor:until_true(is_same)
      editor:type('LH')
      editor:sees('row 50 ')
      editor:until_true(is_same)
    end,
  },
  {
    'the way back leads out of a circle',
    function()
      world.querent('run', 'shop', 'create table staff (id int primary key, boss int references staff)')
      world.querent('run', 'shop', 'insert into staff values (1, 1)')
      local editor = result_of(ORDERS)
      editor:type('<Tab>gd')
      gets(editor, 'Grace')
      editor:type('gd')
      gets(editor, '40 rows')
      editor:type('<Tab>gd')
      gets(editor, 'Grace')
      equal(tabs(editor), {
        ORDERS,
        '*select * from public.customers where id = 2',
        'select * from public.orders where customer_id = 2',
      })
      editor:type('<BS>')
      editor:sees('120 rows')
      -- The smallest one.
      editor = result_of('select * from public.staff where id = 1')
      editor:type('<Tab>gd')
      editor:sees('these are the rows that you are looking at')
      editor:sees('row 1 · boss')
      world.querent('run', 'shop', 'drop table staff')
    end,
  },
  {
    'the way back leads to the new rows when the statement has run again',
    function()
      local editor = result_of(ORDERS)
      editor:type('<Tab>gd')
      gets(editor, 'Grace')
      editor:type('<C-w>k<CR>')
      gets(editor, '120 rows')
      editor:type('<C-w>jL')
      editor:sees('Grace')
      editor:type('<BS>')
      editor:sees('120 rows')
      editor:type('gX')
      editor:sees('Grace')
      editor:type('<BS>')
      editor:sees('the result of `orders order by id` is closed')
    end,
  },
  {
    'on a production or read-only connection it reads without a question',
    function()
      local editor = result_of(ORDERS, { connection = 'reports' })
      editor:type('<Tab>gd')
      editor:sees('Grace')
      editor = result_of(ORDERS, { connection = 'live' })
      editor:type('<Tab>gd')
      editor:sees('Grace')
      editor:sees('PRODUCTION live')
    end,
  },
  {
    'in redis, enter leads to the value of a key and backspace back',
    function()
      world.add_lines('red', { 'kind = "redis"', 'host = "127.0.0.1"', 'port = 63799', 'password = "querent"' })
      local key = 'follow:' .. world.database
      world.querent('run', 'red', ('set %s:one 12345'):format(key))
      world.querent('run', 'red', ('hset %s:two name Ada'):format(key))
      local editor = world.with('red', ('scan 0 match %s:* count 10000\n'):format(key), { width = 120 })
      editor:type('<CR>')
      gets(editor, key .. ':one')
      editor:type('<C-w>jgd')
      editor:sees('Redis has no foreign keys. Enter on the name of a key shows its value')
      editor:type('/two<CR><CR>')
      editor:sees('Backspace back')
      editor:sees('Ada')
      editor:type('<BS>')
      editor:sees(key .. ':one')
      world.querent('run', 'red', ('del %s:one %s:two'):format(key, key))
    end,
  },
  {
    'the result from which somebody comes stays when there are many',
    function()
      local editor = result_of(ORDERS)
      for index = 1, 12 do
        editor:lua(([[
          local session = require('querent.buffers').current_session()
          require('querent.async').go(require('querent.run').run, session, { text = 'select %d as n' }, { from = require('querent.follow').from(session.tabs[1]) })
        ]]):format(index))
        editor:until_true([[return require('querent.buffers').current_session().current.sql == ...]], ('select %d as n'):format(index))
        editor:is_done()
      end
      editor:type('<BS>')
      editor:sees('120 rows')
    end,
  },
}

local PORTS = { mysql = 33069, mariadb = 33079, oracle = 15219 }

for _, name in ipairs({ 'mysql', 'mariadb', 'oracle', 'sqlite' }) do
  table.insert(tests, {
    name .. ' leads to the row of a key with two columns, and from there back to what points to it',
    function()
      world.add_lines(name, name == 'sqlite' and { 'kind = "sqlite"', ('database = "%s"'):format(world.file('follow.db', '')) } or {
        ('kind = "%s"'):format(name == 'mariadb' and 'mysql' or name),
        'host = "127.0.0.1"',
        ('port = %d'):format(PORTS[name]),
        'database = "querent"',
        'user = "querent"',
        'password = "querent"',
      })
      local function run(sql)
        local answer = world.querent('run', name, sql)
        equal(answer:find('[Ee]rror') == nil, true, answer)
      end
      -- A quote, and a backslash, which MySQL and MariaDB take for a part of another character.
      local value = ([['it''s a %sx']]):format(name:find('^m') and '\\\\' or '\\')
      local parent, child = ('fp_' .. world.database:sub(-8)), ('fc_' .. world.database:sub(-8))
      local ok, problem = xpcall(function()
        run(
          ('create table %s (code varchar(20), part int, note varchar(20), primary key (code, part))'):format(parent)
        )
        run(
          ('create table %s (id int primary key, p_code varchar(20), p_part int, foreign key (p_code, p_part) references %s (code, part))'):format(
            child,
            parent
          )
        )
        run(("insert into %s values (%s, 1, 'first')"):format(parent, value))
        run(('insert into %s values (1, %s, 1)'):format(child, value))
        local editor = world.with(name, ('select id, p_code as c, p_part from %s;\n'):format(child), { width = 120 })
        editor:type('<CR>')
        gets(editor, 'row 1 ')
        editor:type('<C-w>j<Tab>')
        editor:sees([[it's a \x]])
        editor:type('gd')
        editor:sees('first')
        editor:sees('Backspace back')
        editor:sees([[it's a \x]])
        -- They stand for that table.
        gets(editor, 'i change')
        editor:type('gd')
        editor:sees(name == 'oracle' and 'ID' or ' id ')
        editor:until_true([[
          local tab = require('querent.results').place().tab
          return #tab.session.tabs == 3 and tab == tab.session.tabs[3] and tab.count == 1
        ]])
        editor:type('<BS>')
        editor:sees('first')
        editor:type('<BS>')
        editor:sees_no('Backspace back')
        equal(place(editor), { 1, 2 })
        editor:type('<S-Tab>gd')
        editor:sees('has no foreign key, and none points to it')
        if name == 'mysql' then
          -- There a backslash is a letter like others, and what Querent writes would mean two of them.
          editor = world.with(name, ("set sql_mode = 'NO_BACKSLASH_ESCAPES';\nselect id, p_code as c, p_part from %s;\n"):format(child), { width = 120 })
          editor:type('<CR>')
          editor:sees('done')
          editor:is_done()
          editor:type('2G<CR>')
          gets(editor, 'row 1 ')
          editor:type('<C-w>j<Tab>gd')
          editor:sees('NO_BACKSLASH_ESCAPES`')
          editor:sees('a value has a backslash')
        end
      end, debug.traceback)
      world.querent('run', name, 'drop table ' .. child)
      world.querent('run', name, 'drop table ' .. parent)
      if not ok then
        error(problem, 0)
      end
    end,
  })
end

return tests
