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

--- Goes to the tab with rows, from one without that has come since.
local function goes_to_rows(editor)
  editor:until_true([[return require('querent.buffers').current_session().current.kind == 'text']])
  editor:is_done()
  editor:goes_to_results()
  editor:lua([[
    for index, tab in ipairs(require('querent.buffers').current_session().tabs) do
      if tab.kind == 'rows' then
        require('querent.results').pick(index)
      end
    end
  ]])
end

--- Waits for the list of names.
local function sees_list(editor)
  editor:until_true('return vim.fn.pumvisible() == 1')
end

--- The column of the letter under the cursor, from 0.
local function letter(editor)
  return editor:lua('return vim.api.nvim_win_get_cursor(0)[2]')
end

local function sql(statement)
  return (world.querent('run', 'shop', statement):gsub('^[^\n]*\n', ''):gsub('\n+$', ''))
end

--- A statement whose rows take as many seconds each as the table `p` says.
local function slow_table()
  for _, statement in ipairs({
    'drop table if exists p',
    'create table p (seconds float8)',
    'insert into p values (0)',
  }) do
    world.querent('run', 'shop', statement)
  end
  return 'select orders.*, pg_sleep((select seconds from p)) from orders order by id;'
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
      -- And not only these five.
      editor:sees('of all sorted by id ↓')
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
      local editor = rows_of('select * from p;', { width = 130 })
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
      -- How many there are now is up to the database.
      editor:sees(' 2 rows · where id > 6')
      shows(editor, 1, { '9', '8' })
      equal(sql('select count(*), max(name) from p where id > 6'), '2\tname 9')
      equal(sql('select name from p where id = 8'), 'eight')
      -- The same condition once more gets what others have changed meanwhile.
      sql("insert into p values (10, 'ten')")
      opens_line(editor)
      editor:sees(' where id > 6 ')
      editor:keys('<CR>')
      shows(editor, 1, { '10', '9', '8' })
      editor:sees(' 3 rows · where id > 6')
      editor:keys('F')
      editor:sees(' 9 rows · sorted by id ↓')
      editor:sees('i change')
      filters(editor, 'id > 6')
      editor:sees(' 3 of 9 rows · where id > 6')
      -- What is saved on the way to a filter counts too.
      editor:keys('F')
      editor:sees(' 9 rows · sorted by id ↓')
      editor:sees('i change')
      editor:keys('ggdd')
      editor:sees('1 deleted, not saved')
      filters(editor, 'id > 6')
      editor:sees('Filter the rows')
      editor:answers('s')
      editor:sees('delete from')
      editor:answers('y')
      editor:sees(' 2 rows · where id > 6')
      shows(editor, 1, { '9', '8' })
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
      editor:sees('these rows are just being filtered. Ctrl-C cancels that')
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
      --- Newer results push out the one on the screen.
      local function pushes_out()
        editor:lua([[
          local tab, left = require('querent.buffers').current_session().current, 25
          _G.is_pushed_out = false
          for _ = 1, left do
            require('querent.client').send('querent/sort', { result = tab.id }, {}, function()
              left = left - 1
              _G.is_pushed_out = left == 0
            end)
          end
        ]])
        editor:until_true('return _G.is_pushed_out')
      end
      pushes_out()
      editor:keys('SS')
      editor:sees('sorted by id ↓')
      shows(editor, 1, { '120', '119' })
      editor:is_done()
      filters(editor, 'id < 4')
      editor:sees(' 3 of 120 rows · where id < 4')
      pushes_out()
      -- The filter is still there to go on from.
      opens_line(editor)
      editor:sees(' where id < 4 ')
      editor:keys('<BS>6<CR>')
      editor:sees(' 5 of 120 rows · where id < 6')
      shows(editor, 1, { '5', '4', '3', '2', '1' })
      pushes_out()
      editor:keys('F')
      editor:sees(' 120 rows · sorted by id ↓')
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
      local editor = rows_of('select * from orders;', { width = 130 })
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
      -- The hints move when it is known where this column leads.
      editor:sees('gd goes to customers')
      editor:click('S sort')
      editor:sees('sorted by customer_id ↑')
      shows(editor, 1, { '4', '5' })
      -- Here too. For where it leads there is no room now.
      editor:sees(' ms    f filter  F all rows  g? keys')
      editor:click('F all rows')
      editor:sees(' 120 rows · sorted by customer_id ↑')
      editor:sees_no('F all rows')
    end,
  },
  {
    'enter applies a condition unless somebody has chosen from the list',
    function()
      local editor = rows_of('select * from orders;')
      opens_line(editor)
      -- A letter is missing, and with it the list has the whole word.
      editor:keys('<C-u>prie > 0 and id < 4')
      editor:sees('prie > 0 and id < 4')
      editor:sends('\27[H')
      editor:keys('<Right><Right><Right>')
      editor:keys('c')
      sees_list(editor)
      editor:keys('<CR>')
      editor:sees(' 3 of 120 rows · where price > 0 and id < 4')
      -- A chosen one takes the place of the word, also of its end behind the cursor.
      opens_line(editor)
      editor:keys('<C-u>cuer > 0 and id < 3')
      editor:sees('cuer > 0 and id < 3')
      editor:sends('\27[H')
      editor:keys('<Right><Right>')
      editor:keys('s')
      sees_list(editor)
      editor:keys('<Down>')
      editor:until_true('return vim.fn.complete_info({ "selected" }).selected == 0')
      editor:keys('<CR>')
      editor:sees(' where customer_id > 0 and id < 3 ')
      editor:sees('Esc leaves')
      editor:keys('<CR>')
      editor:sees(' 2 of 120 rows · where customer_id > 0 and id < 3')
    end,
  },
  {
    'a typed condition is there again and up and down have the earlier ones',
    function()
      local editor = rows_of('select * from orders;')
      opens_line(editor)
      editor:keys('<C-u>id < 4')
      editor:sees(' where id < 4 ')
      editor:keys('<Esc>')
      editor:sees_no('where')
      opens_line(editor)
      editor:sees(' where id < 4 ')
      editor:sees('Down has the value here')
      editor:keys('<Down>')
      editor:sees(' where id = 1 ')
      editor:sees_no('Down has')
      editor:keys('<Up>')
      editor:sees(' where id < 4 ')
      editor:keys('<CR>')
      editor:sees(' 3 of 120 rows · where id < 4')
      filters(editor, 'id < 3 and nme = 1')
      editor:sees('column "nme" does not exist')
      vim.wait(400)
      editor:keys('<Esc>')
      editor:sees(' 3 of 120 rows · where id < 4')
      opens_line(editor)
      editor:sees(' where id < 3 and nme = 1 ')
      editor:sees('column "nme" does not exist')
      editor:sees('Up has earlier ones')
      editor:keys('<Up>')
      editor:sees(' where id < 4 ')
      editor:sees_no('does not exist')
      editor:keys('<Down>')
      editor:sees(' where id < 3 and nme = 1 ')
      editor:keys('<Up>')
      editor:sees(' where id < 4 ')
      editor:keys('<BS>6<CR>')
      editor:sees(' 5 of 120 rows · where id < 6')
      -- The statement of the file begins with all rows and the value under the cursor.
      editor:keys('<C-w>k')
      editor:keys('<CR>')
      editor:sees_no('where')
      editor:is_done()
      editor:goes_to_results()
      editor:sees('i change')
      opens_line(editor)
      editor:sees(' where id = ')
      editor:keys('<Up>')
      editor:sees(' where id < 6 ')
      editor:keys('<CR>')
      editor:sees(' 5 of 120 rows · where id < 6')
    end,
  },
  {
    'a click while somebody writes a condition goes where it was and keeps the text',
    function()
      local editor = rows_of('select * from orders;')
      local function writes(condition)
        opens_line(editor)
        editor:keys('<C-u>' .. condition)
        editor:sees(condition)
      end
      writes('id < 4')
      editor:click('9.00', 1)
      editor:sees_no('Esc leaves')
      editor:sees('row 6 ')
      editor:sees('· price')
      opens_line(editor)
      editor:sees(' where id < 4 ')
      editor:click('customer_id │', 2)
      editor:sees('sorted by customer_id ↑')
      editor:sees_no('Esc leaves')
      writes('id < 5')
      editor:click('select * from orders', 3)
      editor:until_true([[
        local results = require('querent.results')
        return vim.api.nvim_get_current_win() ~= results.window() and vim.bo.filetype == 'sql'
      ]])
      editor:sees_no('Esc leaves')
      equal(editor:lua('return vim.api.nvim_get_mode().mode'), 'n')
      equal(editor:lua('return vim.api.nvim_get_current_line()'), 'select * from orders;')
      editor:goes_to_results()
      opens_line(editor)
      editor:sees(' where id < 5 ')
      editor:keys('<CR>')
      editor:sees(' 4 of 120 rows · where id < 5')
    end,
  },
  {
    'getting more of sorted rows says so and can be cancelled',
    function()
      local editor = rows_of(slow_table(), {
        setup = { max_rows = 5 },
        width = 120,
        waits_for = 'S sort',
        looks_around = true,
      })
      editor:keys('S')
      editor:sees('first 5 rows')
      editor:sees('of all sorted by id ↑')
      editor:is_done()
      sql('update p set seconds = 1')
      editor:keys('M')
      editor:sees('getting more…  Ctrl-C cancels it')
      world.until_it_runs('select * from (')
      editor:keys('<C-c>')
      editor:sees('cancelled. These are the rows of before')
      editor:sees_no('canceling statement')
      editor:sees('first 5 rows')
      editor:is_done()
      shows(editor, 1, { '1', '2', '3', '4', '5' })
      -- Whoever wants the other direction doesn't have to wait for the first one.
      editor:keys('<Tab>S')
      editor:sees('sorting…  Ctrl-C cancels it')
      world.until_it_runs('select * from (')
      sql('update p set seconds = 0')
      editor:keys('S')
      editor:sees('of all sorted by customer_id ↓')
      editor:sees_no('cancelled')
      editor:is_done()
      editor:keys('M')
      editor:sees(' 120 rows · sorted by customer_id ↓')
    end,
  },
  {
    'while a filter runs the next condition can be written and no letter means a row',
    function()
      local editor = rows_of('select * from orders;', { looks_around = true })
      filters(editor, 'pg_sleep(1) is not null')
      editor:sees('filtering…  Ctrl-C cancels it')
      world.until_it_runs('select * from (')
      editor:keys('fdd')
      editor:sees(' where pg_sleep(1) is not nulldd ')
      editor:sees_no('deleted')
      editor:keys('<C-u>id < 4<CR>')
      editor:sees(' 3 of 120 rows · where id < 4')
      editor:sees_no('cancelled')
      editor:is_done()
      -- The end of what runs doesn't take the line away from somebody who is still writing.
      filters(editor, 'id < 9 and pg_sleep(0.1) is not null')
      editor:sees('filtering…')
      opens_line(editor)
      editor:keys('<C-u>id < 7')
      editor:sees(' where id < 7 ')
      editor:is_done()
      editor:sees(' where id < 7 ')
      editor:keys('<CR>')
      editor:sees(' 6 of 120 rows · where id < 7')
      editor:is_done()
      -- It takes a moment until the database stops.
      local line = editor:lua([[
        local tab = require('querent.buffers').current_session().current
        local session = tab.session
        tab.is_arranging, tab.is_awaited, session.order = 'filtering…', true, { cancelled = true }
        require('querent.results').show_info(tab)
        local line = vim.api.nvim_buf_get_lines(tab.buffer, 0, 1, false)[1]
        tab.is_arranging, tab.is_awaited, session.order = nil, nil, nil
        require('querent.results').show_info(tab)
        return line
      ]])
      assert(line:find('cancelling…', 1, true) and not line:find('filtering…', 1, true), line)
    end,
  },
  {
    'a key takes the filter away and its tab has a mark until then',
    function()
      local editor = rows_of('select * from orders;')
      editor:keys('F')
      editor:sees('these rows have no filter')
      editor:sees_no('F all rows')
      filters(editor, 'id > 7')
      editor:sees(' 113 of 120 rows · where id > 7')
      editor:sees('orders ▽')
      editor:sees('F all rows')
      editor:keys('jj')
      editor:sees('row 3 ')
      editor:keys('F')
      editor:sees_no('▽')
      editor:sees_no('where')
      editor:sees(' 120 rows')
      editor:sees('row 10 ')
      world.close_all()
      -- Where there is little room, other hints go first.
      local narrow = rows_of('select * from orders;', { width = 80, waits_for = 'f filter' })
      filters(narrow, 'id > 7')
      narrow:sees('F all rows')
      narrow:sees_no('S sort')
    end,
  },
  {
    'a long condition leaves room for the key that takes it away',
    function()
      for _, case in ipairs({
        { width = 80, max_rows = 5, condition = 'customer_id > 0 and id > 99' },
        { width = 90, max_rows = 5000, condition = 'price > 0 and customer_id in (1, 2, 3, 4) and id > 1', sorts = true },
      }) do
        local editor = rows_of('select * from orders;', {
          width = case.width,
          setup = { max_rows = case.max_rows },
          waits_for = 'f filter',
        })
        if case.sorts then
          editor:keys('<Tab>S')
          editor:sees('by customer_id ↑')
          editor:is_done()
        end
        filters(editor, case.condition)
        editor:sees('F all rows')
        editor:is_done()
        local line = first_line(editor)
        for _, part in ipairs({ ' where ' .. case.condition:sub(1, 11), 'F all rows', 'g? keys' }) do
          assert(line:find(part, 1, true), line)
        end
        assert(vim.fn.strdisplaywidth(line) < case.width, line)
        world.close_all()
      end
    end,
  },
  {
    'an index between two looks is no reason to run the statement again, and a refusal says what is',
    function()
      world.querent('run', 'shop', 'drop table if exists p')
      world.querent('run', 'shop', 'create table p as select g as id from generate_series(1, 20) g')
      -- With two tables, the rows don't tell which ones they are from.
      local editor = rows_of(
        'select a.id from p a join p b on b.id = a.id order by 1;\ncreate index on p (id);\ncreate temp table q (id int);',
        { setup = { max_rows = 5 }, width = 130, waits_for = 'S sort' }
      )
      editor:keys('<C-w>k')
      editor:keys('j')
      editor:keys('<CR>')
      goes_to_rows(editor)
      editor:sees('S sort')
      filters(editor, 'id > 18')
      editor:sees(' 2 rows · where id > 18')
      editor:is_done()
      editor:keys('F')
      editor:sees('first 5 rows')
      editor:is_done()
      editor:keys('<C-w>k')
      editor:keys('j')
      editor:keys('<CR>')
      goes_to_rows(editor)
      editor:sees('there are more')
      editor:keys('M')
      editor:sees('can\'t get more rows: `create temp table q (id int)` has run in this')
      editor:sees('there are more')
      editor:is_done()
      filters(editor, 'id > 18')
      editor:sees('`create temp table q (id int)` has run')
      editor:sees('Run the statement again')
      vim.wait(400)
      editor:keys('<Esc>')
      editor:sees('first 5 rows')
    end,
  },
  {
    'the name of a table in front of a column is explained',
    function()
      local editor = rows_of(
        'select o.id, c.name from orders o join customers c on c.id = o.customer_id order by 1;',
        { waits_for = 'S sort' }
      )
      filters(editor, 'o.id = 3')
      editor:sees('write `id` without `o.`')
      vim.wait(400)
      editor:keys('<C-u>id = 3<CR>')
      editor:sees(' rows · where id = 3')
      shows(editor, 1, { '3' })
    end,
  },
  {
    'what may write is not asked about on production only to be refused then',
    function()
      world.querent('run', 'shop', 'drop table if exists p')
      world.querent('run', 'shop', 'create table p (id int)')
      local statement = 'insert into p select g from generate_series(1, 9) g returning *;'
      local editor = world.with('live', statement .. '\n', { setup = { max_rows = 5 } })
      editor:keys('<CR>')
      editor:sees('Yes, run it on live')
      editor:answers('y')
      editor:sees('first 5 rows')
      editor:is_done()
      editor:goes_to_results()
      editor:keys('S')
      editor:sees('the rows can\'t be sorted: the statement would have to run once more')
      editor:sees_no('Yes, run it on live')
      editor:keys('M')
      editor:sees('so it doesn\'t run again by itself')
      editor:sees_no('Yes, run it on live')
      equal(sql('select count(*) from p'), '9')
    end,
  },
  {
    'a narrow window shows less of a condition but always how to cancel and how to save',
    function()
      local editor = rows_of('select * from orders;', { width = 80, looks_around = true })
      local condition = 'id < 50 and price > 0 and customer_id in (1, 2, 3, 4) and detail is not null'
      filters(editor, condition)
      editor:sees('49 of 120 rows · where id < 50 and price > 0')
      -- In the line, a sign says that it has begun already.
      opens_line(editor)
      editor:sees(' where …')
      editor:keys('<Esc>')
      editor:sees('49 of 120 rows')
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
    error = '`nme` is no column of this result',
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
  'the steps of a plan in mysql stay together and in their order',
  function()
    world.add_lines('steps', KINDS[1].lines)
    local editor = world.with('steps', 'select 1 as one union select 2;\n', { width = 130 })
    editor:command('Querent explain')
    editor:sees('planned, not run')
    editor:is_done()
    editor:goes_to_results()
    -- What is typed right behind a refused `f` was meant for its line, so it comes last.
    for _, key in ipairs({ 'S', 'F', 'f' }) do
      editor:lua([[require('querent.util').clear_message()]])
      editor:sees_no('the steps of a plan')
      editor:keys(key)
      editor:sees('these are the steps of a plan')
    end
    local line = first_line(editor)
    assert(not line:find('S sort', 1, true) and not line:find('f filter', 1, true), line)
    world.querent('connection', 'remove', 'steps', '--yes')
  end,
})

table.insert(tests, {
  'after another database is used in mysql the rows of before are not filtered with its tables',
  function()
    world.add_lines('root', {
      'kind = "mysql"',
      'host = "127.0.0.1"',
      'port = 33069',
      'database = "querent"',
      'user = "root"',
      'password = "querent"',
    })
    local a, b = 'arranged_a' .. world.database:sub(-8), 'arranged_b' .. world.database:sub(-8)
    local function run(statement)
      return world.querent('run', 'root', statement)
    end
    local ok, problem = xpcall(function()
      for _, name in ipairs({ a, b }) do
        run('create database ' .. name)
        run(('create table %s.customers (id int primary key, name varchar(30))'):format(name))
        run(("insert into %s.customers values (1, '%s'), (2, '%s')"):format(name, name, name))
      end
      local file = ('use %s;\nselect * from customers;\nuse %s;\n'):format(b, a)
      local editor = world.with('root', file)
      editor:keys('<CR>')
      editor:sees('done')
      editor:is_done()
      editor:keys('j')
      editor:keys('<CR>')
      editor:sees('row 1 ')
      editor:is_done()
      editor:keys('j')
      editor:keys('<CR>')
      goes_to_rows(editor)
      editor:sees('i change')
      shows(editor, 2, { b, b })
      -- The same statement would read the other table by now.
      filters(editor, 'id = 1')
      editor:sees('Run the statement again first')
      vim.wait(400)
      editor:keys('<Esc>')
      editor:sees_no('Esc leaves')
      shows(editor, 2, { b, b })
      -- And what is saved goes into the table on the screen.
      editor:keys('<Tab>s')
      editor:sees('takes it')
      editor:keys('Ida<CR>')
      editor:sees('1 changed, not saved')
      editor:keys('<C-s>')
      editor:sees('update')
      editor:answers('y')
      editor:sees('1 row saved')
      local function name(database)
        return run(('select name from %s.customers where id = 1'):format(database))
      end
      assert(name(b):find('Ida', 1, true), name(b))
      assert(name(a):find(a, 1, true), name(a))
    end, debug.traceback)
    for _, name in ipairs({ a, b }) do
      run('drop database if exists ' .. name)
    end
    world.querent('connection', 'remove', 'root', '--yes')
    if not ok then
      error(problem, 0)
    end
  end,
})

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
