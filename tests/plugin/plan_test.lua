--- How a database runs a statement: as it would, and as it did while it was measured.
local world = require('world')
local equal = world.equal

local ORDERS = 'select * from orders where id < 50'

--- A name that nobody else on a shared server has.
local function own(name)
  return ('%s_%s'):format(name, world.database:sub(-8))
end

--- What has run last, and how many rows it has returned.
local function last_run(editor)
  return editor:lua([[
    local entries = require('querent.memory').records('history/shop')
    local entry = entries[#entries]
    return { entry.sql, entry.rows or 'no rows' }
  ]])
end

local function titles(editor)
  return editor:lua([[
    return vim.tbl_map(function(tab)
      return tab.title
    end, require('querent.buffers').current_session().tabs)
  ]])
end

--- The lines of the tab on the screen, each with what stands in front of it.
local function plan(editor)
  return editor:lua([[
    local tab = require('querent.buffers').current_session().current
    local marks = vim.api.nvim_create_namespace('querent.plan')
    local found = {}
    for number, line in ipairs(vim.api.nvim_buf_get_lines(tab.buffer, 0, -1, false)) do
      local front = ''
      for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(tab.buffer, marks, { number - 1, 0 }, { number - 1, -1 }, { details = true })) do
        front = front .. (mark[4].virt_text and mark[4].virt_text[1][1] or '')
      end
      found[number] = front .. line
    end
    return table.concat(found, '\n')
  ]])
end

local function has(text, part)
  assert(text:find(part, 1, true), ('no `%s` in:\n%s'):format(part, text))
end

--- Presses keys that run something, once nothing else runs.
local function run(editor, keys)
  editor:is_done()
  editor:keys(keys)
end

local function explain(editor, how)
  editor:is_done()
  editor:command('Querent explain' .. (how and ' ' .. how or ''))
end

local function press_right(editor, text)
  for row, line in ipairs(editor:lines()) do
    local at = line:find(text, 1, true)
    if at then
      for _, action in ipairs({ 'press', 'release' }) do
        vim.rpcrequest(editor.channel, 'nvim_input_mouse', 'right', action, '', 0, row - 1, vim.api.nvim_strwidth(line:sub(1, at)))
      end
      return
    end
  end
  error('there is no ' .. text)
end

--- The shares of the steps of a plan, in percent.
local function shares(text)
  local found = require('querent.plan').shares(vim.split(text, '\n'))
  return vim.tbl_map(function(share)
    return math.floor(share * 100 + 0.5)
  end, found)
end

local tests = {
  {
    'the plan of the statement under the cursor is shown, and nothing runs',
    function()
      local editor = world.with('shop', ORDERS .. ';\ndelete from orders where id = 50;\n', { width = 80 })
      explain(editor)
      editor:sees('planned, not run')
      editor:sees('1 plan: orders where id < 50')
      editor:sees('Estimates. `:Querent explain analyze` runs the statement and measures.')
      has(plan(editor), '(cost=')
      editor:keys('2G')
      explain(editor)
      editor:sees('2 plan: delete orders where')
      has(plan(editor), 'Delete on orders')
      editor:sees('id = 50;   planned, not run')
      -- They stay when something else runs, as rows do.
      run(editor, '1G<CR>')
      editor:sees('49 rows')
      equal(titles(editor), { 'plan: orders where id < 50', 'plan: delete orders where id …', 'orders where id < 50' })
      editor:keys('2G')
      explain(editor)
      editor:sees('planned, not run')
      equal(last_run(editor), { ORDERS, 49 }, 'nothing has run since')
      equal(world.querent('run', 'shop', 'select count(*) from orders'):match('\n(%d+)'), '120')
    end,
  },
  {
    'with a range, it is the plan of the one statement in these lines',
    function()
      local editor = world.with('shop', 'select *\nfrom customers;\nselect * from orders;\n', { width = 80 })
      editor:type('ggVj:Querent explain<CR>')
      editor:sees('1 plan: customers')
      editor:is_done()
      editor:type('ggVG:Querent explain<CR>')
      editor:sees('a plan is for one statement, and there are 2 in these lines')
      equal(titles(editor), { 'plan: customers' })
    end,
  },
  {
    'a measured statement says where its time went, and runs without a question when it only reads',
    function()
      local sql = 'select c.name, count(*) from orders o join customers c on c.id = o.customer_id group by c.name order by c.name'
      local editor = world.with('shop', sql .. ';\n', { width = 120, height = 40 })
      explain(editor, 'analyze')
      editor:sees('measured · ')
      editor:sees('1 measured: orders o join customers')
      local text = plan(editor)
      has(text, "In front: each step's own part of the time. Most: ")
      has(text, 'Execution Time: ')
      local sum, steps = 0, 0
      for line in text:gmatch('[^\n]+') do
        local number = line:match('^ *(%d+)%%')
        sum, steps = sum + (number or 0), steps + (line:find('actual time') and 1 or 0)
        assert((line:find('actual time') ~= nil) == (line:find('^ *<?%d+%%') ~= nil), line)
      end
      assert(steps > 3 and sum > 100 - steps and sum < 100 + steps, text)
      equal(last_run(editor), { 'explain (analyze, buffers) ' .. sql, 'no rows' })
    end,
  },
  {
    'copying a plan takes it as the database has written it',
    function()
      local editor = world.with('shop', ORDERS .. ';\n', { width = 80 })
      explain(editor, 'analyze')
      editor:sees('measured · ')
      editor:is_done()
      editor:type('<C-w>j')
      editor:sees('Y copy')
      local function register()
        return editor:lua('return vim.fn.getreg(\'"\')')
      end
      editor:type('Y')
      editor:sees('the plan copied')
      local text = register()
      -- Which step it is, is for the database to decide.
      assert(text:find('^%u[%a ]+ on orders  %(cost='), text)
      assert(text:find('\nExecution Time: [%d.]+ ms$'), text)
      editor:type('GVkY')
      editor:sees('the selected text copied')
      equal(register(), text:match('\n(Planning Time: [^\n]+\nExecution Time: .+)$'))
    end,
  },
  {
    'measuring a change asks first, and says that it has run',
    function()
      world.querent('run', 'shop', 'create table gone as select n from generate_series(1, 5) n')
      local function rows()
        return world.querent('run', 'shop', 'select count(*) from gone'):match('\n(%d+)')
      end
      local editor = world.with('shop', 'delete from gone;\n')
      explain(editor, 'analyze')
      editor:sees('To measure it, the database runs this statement, and what it changes stays:')
      editor:sees('explain (analyze, buffers) delete from gone')
      editor:answers('<CR>')
      editor:sees('nothing was run')
      equal(rows(), '5')
      explain(editor, 'analyze')
      editor:sees('To measure it')
      editor:answers('y')
      editor:sees('The statement has run.')
      editor:sees('1 measured: delete gone')
      equal(rows(), '0')
      world.querent('run', 'shop', 'drop table gone')
    end,
  },
  {
    'in an open transaction a plan changes nothing, and what is measured can be undone',
    function()
      world.querent('run', 'shop', 'create table gone as select n from generate_series(1, 5) n')
      local editor = world.with('shop', 'begin;\ndelete from gone where n = 1;\nselect count(*) as many from gone;\n')
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:keys('2G')
      explain(editor)
      editor:sees('planned, not run')
      editor:sees('transaction open')
      explain(editor, 'analyze')
      editor:sees('It changes what the open transaction')
      editor:answers('y')
      editor:sees('The statement has run.')
      editor:sees('The transaction is open.')
      run(editor, '3G<CR>')
      editor:sees('1 row ')
      equal(editor:result().row, { '4' })
      editor:is_done()
      editor:command('Querent rollback')
      editor:sees('the changes are undone')
      equal(world.querent('run', 'shop', 'select count(*) from gone'):match('\n(%d+)'), '5')
      world.querent('run', 'shop', 'drop table gone')
    end,
  },
  {
    'values for parameters are asked for, and a result leads to its plan and back',
    function()
      local editor = world.with('shop', 'select * from orders where id < :most;\nselect * from nowhere;\n', { width = 110 })
      explain(editor)
      editor:sees('Values for shop')
      editor:sees('Enter explains it, Esc leaves')
      editor:keys('50')
      editor:answers('<CR>')
      editor:sees('planned, not run')
      editor:sees(':most = 50')
      has(plan(editor), 'id < 50')
      run(editor, '<CR>')
      editor:sees('Enter runs it')
      editor:answers('<CR>')
      editor:sees('49 rows')
      editor:keys('<C-w>j')
      editor:sees('K whole row')
      explain(editor)
      editor:sees('Backspace back')
      has(plan(editor), 'id < 50')
      -- From one plan to the other.
      explain(editor, 'analyze')
      editor:sees('measured · ')
      has(plan(editor), 'actual time')
      editor:keys('<BS>')
      editor:sees('planned, not run')
      editor:keys('<BS>')
      editor:sees('49 rows')
      -- An error is marked where it is in the text.
      editor:keys('<C-w>k2G')
      explain(editor)
      editor:sees('relation "nowhere" does not exist')
      editor:sees('Enter goes to line 2')
      editor:goes_to_results()
      editor:type('<CR>')
      editor:until_true('return vim.w.querent == nil and vim.api.nvim_win_get_cursor(0)[1] == 2')
    end,
  },
  {
    'the menu of the right mouse button has both where they make sense',
    function()
      world.add_lines('lite', { 'kind = "sqlite"', ('database = "%s"'):format(world.file('plans.db', '')) })
      world.querent('run', 'lite', 'create table t (id integer primary key, name text)')
      local editor = world.with('shop', 'select 1;\n' .. ORDERS .. ';\n', { before = 'vim.o.mouse = "a"' })
      press_right(editor, 'orders')
      editor:sees('Explain analyze plan')
      editor:click('Explain plan')
      editor:sees('1 plan: orders where id < 50')
      editor:is_done()
      press_right(editor, 'orders where id < 50;')
      editor:sees('Explain plan')
      editor:click('Explain analyze plan')
      editor:sees('2 measured: orders')
      editor:is_done()
      -- SQLite measures nothing.
      editor:command('edit ' .. world.file('lite.sql', 'select * from t order by name;\n'))
      editor:command('Querent connect lite')
      editor:until_true('return vim.b.querent == ...', 'lite')
      editor:sees('from t order')
      editor:until_true("return require('querent.connections').rules('lite') ~= nil")
      press_right(editor, 'from t')
      editor:sees('Explain plan')
      editor:sees_no('Explain analyze plan')
      editor:click('Explain plan')
      editor:sees('planned, not run')
      local text = plan(editor)
      has(text, 'SCAN t')
      has(text, 'USE TEMP B-TREE FOR ORDER BY')
      explain(editor, 'analyze')
      editor:sees("SQLite can't measure a statement")
      -- It is the menu of all windows.
      editor:command('edit ' .. world.file('notes.txt', 'a text\n'))
      editor:sees('a text')
      press_right(editor, 'a text')
      editor:sees('Select All')
      editor:sees_no('Explain plan')
    end,
  },
  {
    'on production a plan asks when a function could change something',
    function()
      local editor = world.with('live', 'select twice(2);\nselect * from orders;\n')
      explain(editor)
      editor:sees("Querent isn't certain that planning this changes nothing:")
      editor:sees('PRODUCTION: live')
      editor:answers('<CR>')
      editor:sees('nothing was run')
      explain(editor)
      editor:sees('PRODUCTION: live')
      editor:answers('y')
      editor:sees('planned, not run')
      editor:keys('2G')
      explain(editor)
      editor:sees('2 plan: orders')
      explain(editor, 'analyze')
      editor:sees('measured · ')
    end,
  },
  {
    'a slow step is explained in one sentence when its numbers show it',
    function()
      world.querent('run', 'shop', 'create table events as select g as id, g % 3000 as "Order", g % 2 as kind from generate_series(1, 30000) g')
      local editor = world.with('shop', 'select * from events where "Order" = 77;\nselect * from events where kind = 1;\n', { width = 120, setup = { max_rows = 2 } })
      explain(editor, 'analyze')
      editor:sees('The database has read 30,000 rows of events, one after the other, and kept 10. An index on Order may help.')
      -- The limit for rows isn't one for the lines of a plan.
      has(plan(editor), 'Execution Time: ')
      editor:keys('2G')
      explain(editor, 'analyze')
      editor:sees('2 measured: ')
      equal(plan(editor):find('may help', 1, true), nil)
      world.querent('run', 'shop', 'drop table events')
      local advice = function(text)
        return require('querent.plan').advice(vim.split(text, '\n'))
      end
      local function scan(filter, kept, name)
        return ('Seq Scan on %s  (cost=1..2 rows=3 width=4) (actual time=0.1..9.000 rows=%s loops=1)\n  Filter: %s\n  Rows Removed by Filter: 5000'):format(name or 't', kept or '7.00', filter)
      end
      for filter, columns in pairs({
        ["((status)::text = 'it''s or'::text)"] = 'status',
        ['((a = 7) AND (b > 3))'] = 'a or b',
        ['(7 = a)'] = 'a',
        ["(id = ANY ('{1,2}'::integer[]))"] = 'id',
        -- No index helps here, or only one of another kind.
        ['((a = 7) OR (b = 3))'] = false,
        ["(note ~~ '%x%'::text)"] = false,
        ["(lower(name) = 'a'::text)"] = false,
        ['(a <> 7)'] = false,
        ['(a = b)'] = false,
        ['(price > (amount * 2))'] = false,
      }) do
        local said = advice(scan(filter))
        has(said, 'The database has read 5,007 rows of t, one after the other, and kept 7.')
        equal(said:match('An index on (.*) may help'), columns or nil, filter)
      end
      has(advice(scan('(o.a = 7)', nil, 'orders o')), 'rows of orders, one after the other, and kept 7. An index on a may')
      equal(advice(scan('(a = 7)', '4000.00')), nil, 'most rows were kept')
      equal(advice((scan('(a = 7)'):gsub('\n.*', ''))), nil, 'all rows were wanted')
      equal(advice((scan('(a = 7)'):gsub('5000', '90'))), nil, 'there are few rows')
      -- Three processes, and the numbers are those of one.
      has(
        advice([[
Gather  (cost=1..2 rows=3 width=4) (actual time=1.000..10.000 rows=3.00 loops=1)
  Workers Launched: 2
  ->  Parallel Seq Scan on t  (cost=1..2 rows=3 width=4) (actual time=0.010..9.000 rows=22.33 loops=3)
        Filter: (a = 7)
        Rows Removed by Filter: 66644]]),
        'The database has read about 199,999 rows of t, one after the other, and kept about 67.'
      )
      -- Another step is the slow one.
      equal(
        advice([[
Sort  (cost=1..2 rows=3 width=4) (actual time=99.000..100.000 rows=7.00 loops=1)
  ->  Seq Scan on t  (cost=1..2 rows=3 width=4) (actual time=0.010..9.000 rows=7.00 loops=1)
        Filter: (a = 7)
        Rows Removed by Filter: 5000]]),
        nil
      )
      equal(
        advice([[
-> Sort: t.a  (cost=1.2 rows=3) (actual time=90..90 rows=3 loops=1)
    -> Filter: (t.a = 77)  (cost=1.2 rows=3) (actual time=0.01..89 rows=3 loops=1)
        -> Table scan on t  (cost=1.2 rows=3) (actual time=0.01..70 rows=2e+5 loops=1)]]),
        'The database has read 200,000 rows of t, one after the other, and kept 3. An index on a may help.'
          .. ' If there is one, this plan doesn\'t use it.'
      )
    end,
  },
  {
    'a plan that is not all here says so, and nothing is worked out from it',
    function()
      local tab = { plan = 'measured', class = 'write', database = 'postgres', truncated = true }
      local text = [[
Sort  (cost=1..2 rows=3 width=4) (actual time=9.500..10.000 rows=3.00 loops=1)
  ->  Seq Scan on a  (cost=1..2 rows=3 width=4) (actual time=0.010..2.000 rows=3.00 loops=1)]]
      local lines = require('querent.plan').lines(tab, { text = text, note = 'The statement has run.' })
      equal(vim.list_slice(lines, 1, 3), { ' This plan is too long to be all here. A part of it is missing.', ' The statement has run.', '' })
      equal(tab.tree.shares, nil)
      tab.truncated = nil
      lines = require('querent.plan').lines(tab, { text = text, note = 'The statement has run.' })
      has(lines[2], 'Most: Sort, 80%')
    end,
  },
  {
    'the keys of a plan are those that do something there',
    function()
      local editor = world.with('shop', ORDERS .. ';\nselect nothing;\n', { width = 110, height = 50 })
      explain(editor)
      editor:sees('planned, not run')
      editor:is_done()
      editor:type('<C-w>jg?')
      editor:sees('Copy the plan, or the lines that are selected')
      editor:sees('Show these keys')
      for _, text in ipairs({ 'Show all changes as SQL', 'Add a row', 'Undo a change', 'Set it to null', 'Show the whole row', 'foreign key', 'Get more rows' }) do
        editor:sees_no(text)
      end
      editor:type('q<C-w>k2G<CR>')
      editor:sees('column "nothing" does not exist')
      editor:is_done()
      editor:type('<C-w>jg?')
      editor:sees('Go to the place of the error in the SQL')
      editor:sees_no('Copy the plan')
    end,
  },
  {
    'what has no plan is not marked as a mistake in the file',
    function()
      local editor = world.with('shop', 'create table never (id int);\nselect 1;\n', { width = 120 })
      explain(editor)
      editor:sees('a plan can only be shown of a statement that begins with select')
      explain(editor, 'analyze')
      editor:sees('a plan can only be shown of a statement that begins with select')
      editor:is_done()
      equal(editor:lua('return #vim.diagnostic.get(0)'), 0)
      equal(titles(editor), {})
    end,
  },
  {
    'redis has no plans and says so',
    function()
      world.add_lines('red', { 'kind = "redis"', 'host = "127.0.0.1"', 'port = 63799', 'password = "querent"' })
      local editor = world.with('red', 'get nothing\n', { before = 'vim.o.mouse = "a"' })
      explain(editor)
      editor:sees('no query plans')
      -- What kind it is comes with the list of connections.
      editor:until_true("return require('querent.connections').rules('red') ~= nil")
      press_right(editor, 'get nothing')
      editor:sees('Select All')
      editor:sees_no('Explain plan')
    end,
  },
  {
    'the time of a step is without the steps below it',
    function()
      equal(
        shares([[
Sort  (cost=1..2 rows=3 width=4) (actual time=9.500..10.000 rows=3.00 loops=1)
  Sort Key: a
  ->  Nested Loop  (cost=1..2 rows=3 width=4) (actual time=0.100..9.000 rows=3.00 loops=1)
        ->  Seq Scan on a  (cost=1..2 rows=3 width=4) (actual time=0.010..2.000 rows=3.00 loops=1)
        ->  Index Scan using b_pkey on b  (cost=1..2 rows=3 width=4) (actual time=0.001..2.000 rows=1.00 loops=3)
              Index Cond: (id = a.b)
        ->  Seq Scan on c  (cost=1..2 rows=3 width=4) (never executed)
Planning Time: 0.100 ms
Execution Time: 10.100 ms]]),
        { [1] = 10, [3] = 10, [4] = 20, [5] = 60, [7] = 0 }
      )
      -- Three processes at the same time.
      equal(
        shares([[
Gather  (cost=1..2 rows=3 width=4) (actual time=1.000..10.000 rows=3.00 loops=1)
  Workers Planned: 2
  Workers Launched: 2
  ->  Nested Loop  (cost=1..2 rows=3 width=4) (actual time=0.100..9.000 rows=3.00 loops=3)
        ->  Parallel Seq Scan on a  (cost=1..2 rows=3 width=4) (actual time=0.010..3.000 rows=3.00 loops=3)
        ->  Index Scan using b_pkey on b  (cost=1..2 rows=3 width=4) (actual time=0.001..0.010 rows=1.00 loops=1500)]]),
        { [1] = 10, [4] = 10, [5] = 30, [6] = 50 }
      )
      -- It runs when somebody reads from it, and a foreign key is checked at the end.
      equal(
        shares([[
Delete on t  (cost=1..2 rows=3 width=4) (actual time=5.000..5.000 rows=0.00 loops=1)
  CTE old
    ->  Seq Scan on u  (cost=1..2 rows=3 width=4) (actual time=0.010..3.000 rows=3.00 loops=1)
  ->  CTE Scan on old o  (cost=1..2 rows=3 width=4) (actual time=0.010..4.000 rows=3.00 loops=1)
Trigger for constraint u_t_fkey: time=5.000 calls=3
Execution Time: 10.100 ms]]),
        { [1] = 10, [3] = 30, [4] = 10, [5] = 50 }
      )
      -- MySQL draws the same tree.
      equal(
        shares([[
-> Sort: t.a  (cost=1.2 rows=3) (actual time=3.99..4 rows=3 loops=1)
    -> Filter: (t.a > 1)  (cost=1.2 rows=3) (actual time=0.01..3 rows=3 loops=1)
        -> Table scan on t  (cost=1.2 rows=3) (actual time=0.01..1e+0 rows=3 loops=1)]]),
        { 25, 50, 25 }
      )
      equal(shares('Seq Scan on a  (cost=1..2 rows=3 width=4) (actual rows=3.00 loops=1)'), {})
      equal(shares('Seq Scan on a  (cost=1..2 rows=3 width=4)\n  Filter: (a > 1)'), {})
    end,
  },
}

local PORTS = { mysql = 33069, mariadb = 33079, oracle = 15219 }

for _, name in ipairs({ 'mysql', 'mariadb', 'oracle' }) do
  table.insert(tests, {
    name .. ' shows a plan in its own way, and says what it can measure',
    function()
      local t = own('plans')
      world.add_lines(name, {
        ('kind = "%s"'):format(name == 'mariadb' and 'mysql' or name),
        'host = "127.0.0.1"',
        ('port = %d'):format(PORTS[name]),
        'database = "querent"',
        'user = "querent"',
        'password = "querent"',
      })
      world.querent('run', name, ('create table %s (id int primary key, note varchar(20))'):format(t))
      local ok, problem = xpcall(function()
        world.querent('run', name, ("insert into %s values (1, 'a')"):format(t))
        local text = {
          ("select * from %s where note = 'a' order by note;"):format(t),
          ('delete from %s;'):format(t),
          ("update %s set note = (select 'b');"):format(t),
          ('delete a from %s as a where a.id in (select id from (select id from %s) as b);'):format(t, t),
          '',
        }
        local editor = world.with(name, table.concat(text, '\n'), { width = 120 })
        explain(editor)
        editor:sees('planned, not run')
        if name == 'oracle' then
          has(plan(editor), '| Id  | Operation')
          has(plan(editor), 'TABLE ACCESS FULL')
          explain(editor, 'analyze')
          editor:sees("Querent can't measure statements of Oracle")
        else
          -- A table, as the database gives it.
          editor:sees('select_type │ table')
          editor:sees(' ALL ')
          -- It looks like rows, but there is nothing to change.
          editor:is_done()
          editor:type('<C-w>ji')
          editor:sees("this can't be changed: it is a plan, which the database has written")
          -- What comes right behind such a key is ignored, until Esc.
          editor:type('<Esc>g?')
          editor:sees('Show the whole value under the cursor')
          editor:sees_no('Show all changes as SQL')
          editor:type('q<C-w>k')
          editor:sees_no('Show the whole value under the cursor')
          explain(editor, 'analyze')
          editor:sees('measured · ')
          if name == 'mysql' then
            has(plan(editor), '%  -> Filter: (')
          else
            editor:sees('r_rows')
          end
        end
        editor:keys('2G')
        explain(editor)
        editor:sees('plan: delete')
        if name == 'mariadb' then
          explain(editor, 'analyze')
          editor:sees('To measure it, the database runs this statement')
          editor:answers('y')
          editor:sees('measured: delete')
        elseif name == 'mysql' then
          -- Of one table, without a question: there would be nothing to see.
          explain(editor, 'analyze')
          editor:sees("MySQL can't measure a change of one table. `:Querent explain` shows its plan")
          -- This only MySQL knows.
          editor:keys('3G')
          explain(editor, 'analyze')
          editor:sees('It changes no row, but the functions in it run:')
          editor:answers('y')
          editor:sees("MySQL can't measure this statement. It changed no row itself,")
          editor:sees('plan: update')
          editor:is_done()
          equal(editor:screen():find('measured: update', 1, true), nil)
          editor:keys('4G')
          explain(editor, 'analyze')
          editor:sees('To measure it, MySQL reads what this statement reads')
          editor:answers('y')
          editor:sees('measured: delete')
          editor:sees('MySQL changes no row when it measures a change.')
        end
        local left = world.querent('run', name, 'select count(*) from ' .. t):match('\n%s*(%d+)')
        equal(left, name == 'mariadb' and '0' or '1')
      end, debug.traceback)
      world.querent('run', name, 'drop table ' .. t)
      if not ok then
        error(problem, 0)
      end
    end,
  })
end

return tests
