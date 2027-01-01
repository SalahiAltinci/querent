--- The history of statements.
local world = require('world')
local equal = world.equal

local function lines_of(path)
  local found = {}
  for line in io.lines(path) do
    if line ~= '' then
      table.insert(found, vim.json.decode(line))
    end
  end
  return found
end

--- Presses a key that runs something and waits for its end.
local function run(editor, keys, outcome)
  editor:type(keys)
  editor:sees(outcome)
  editor:is_done()
end

local function buffer_of(editor)
  return editor:lua('return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), "\\n")')
end

return {
  {
    'a statement of the history comes back below the one at the cursor and does not run',
    function()
      world.fill()
      local env = world.fresh_home()
      local text = 'select nope;\ndelete from t where id = 1;\n\nselect 42 as answer\n\n\n'
      local editor = world.with('shop', text, { env = env })
      run(editor, 'gg<CR>', 'column "nope" does not exist')
      run(editor, 'j<CR>', '1 row changed')
      editor:type('4Ggh')
      editor:sees('1 changed  delete from t where id = 1')
      editor:sees('failed  select nope')
      editor:type('delete')
      editor:sees_no('failed')
      editor:type('<CR>')
      editor:sees_no('Type to search')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 8')
      -- The statement before had no semicolon, so both would be one.
      equal(
        buffer_of(editor),
        'select nope;\ndelete from t where id = 1;\n\nselect 42 as answer;\n\ndelete from t where id = 1;\n\n'
      )
      equal(editor:lua('return vim.api.nvim_win_get_cursor(0)'), { 6, 0 })
      vim.wait(300)
      editor:is_done()
      equal(world.count(), 9)
      editor:type('u')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 6')
    end,
  },
  {
    'the history opens from the rows and from the tree, and the statement goes into the file',
    function()
      local editor = world.with('shop', 'select 1 as first;\nselect 2 as second;\n', { env = world.fresh_home() })
      run(editor, '<CR>', '1 row,')
      run(editor, 'j<CR>', 'second')
      local function takes(keys)
        editor:type(keys)
        editor:sees('Type to search')
        editor:type('first')
        editor:sees_no('1 row  select 2')
        editor:type('<CR>')
        editor:sees_no('Type to search')
        editor:until_true('return vim.w.querent == nil and vim.fn.getline(".") == "select 1 as first;"')
      end
      takes('<C-w>jgh')
      takes('<C-w>j\27[101;9u')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      takes('gg\27[101;9u')
      equal(editor:lua([[
        local found = 0
        for _, line in ipairs(vim.api.nvim_buf_get_lines(0, 0, -1, false)) do
          found = found + (line == 'select 1 as first;' and 1 or 0)
        end
        return found
      ]]), 4)
    end,
  },
  {
    'saved rows are in the history, one entry for each save, and a password is not',
    function()
      world.querent('run', 'shop', 'drop table if exists kept')
      world.querent('run', 'shop', 'create table kept (id int primary key, name text, password text)')
      world.querent('run', 'shop', "insert into kept values (1, 'Ada', 'a'), (2, 'Eva', 'b')")
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select id, name from kept order by id;\nselect * from kept;\n', { env = env, width = 120 })
      local path = home .. '/history/shop.jsonl'
      local function opens(keys)
        editor:type(keys)
        editor:sees('row 1 ')
        editor:is_done()
        editor:type('<C-w>j')
        editor:sees('i change')
      end
      local function save(answer, outcome)
        editor:type(':w<CR>')
        editor:sees('No, go on editing')
        editor:answers(answer)
        editor:sees(outcome)
      end
      opens('<CR>')
      editor:type('gg<Tab>AX<CR>jAY<CR>')
      editor:sees('2 changed')
      save('<CR>', 'nothing was saved')
      equal(#lines_of(path), 1)
      save('y', '2 rows saved')
      editor:is_done()
      local entry = lines_of(path)[2]
      equal({ entry.changed, entry.saved }, { 2, true })
      local first, second = entry.sql:match('^(.-);\n(.*)$')
      assert(first:find("name = 'AdaX'", 1, true) and second:find("name = 'EvaY'", 1, true), entry.sql)
      -- One that the database refuses.
      editor:type('o1<Tab>Bo<CR>')
      editor:sees('1 new')
      save('y', 'not saved')
      editor:is_done()
      equal(lines_of(path)[3].failed, 'failed')
      editor:type('U<C-w>k')
      opens('j<CR>')
      editor:type('gg<Tab><Tab>sgeheim<CR>')
      editor:sees('1 changed')
      save('y', '1 row saved')
      editor:is_done()
      local last = lines_of(path)
      last = last[#last]
      equal({ last.withheld, last.sql, last.saved, last.changed }, { 'update', nil, true, 1 })
      assert(not table.concat(vim.fn.readfile(path)):find('geheim'))
      editor:type('<C-w>kgh')
      editor:sees('2 changed  rows: update')
      editor:sees('1 changed  rows: update ... not kept')
      editor:type('AdaX')
      editor:sees('-- From changed rows of a result')
      editor:sees_no('not kept')
      editor:type('<CR>')
      editor:until_true([[return table.concat(vim.fn.getline(1, '$'), ' '):find("'EvaY'", 1, true) ~= nil]])
      editor:command('Querent history off shop')
      editor:sees('nothing more is written down')
      local count = #lines_of(path)
      opens('<C-w>j:1<CR><C-w>kgg<CR>')
      editor:type('gg<Tab>AZ<CR>')
      editor:sees('1 changed')
      save('y', '1 row saved')
      editor:is_done()
      equal(#lines_of(path), count)
    end,
  },
  {
    'a save in a transaction says what became of it',
    function()
      world.querent('run', 'shop', 'drop table if exists kept')
      world.querent('run', 'shop', 'create table kept (id int primary key, name text)')
      world.querent('run', 'shop', "insert into kept values (1, 'Ada')")
      local env, home = world.fresh_home()
      local path = home .. '/history/shop.jsonl'
      local editor = world.with('shop', 'begin;\nselect * from kept;\n', { env = env, width = 120 })
      local function saves(value)
        editor:type('gg<CR>')
        editor:sees('transaction open')
        editor:is_done()
        editor:type('j<CR>')
        editor:sees('row 1 ')
        editor:is_done()
        editor:type('<C-w>j')
        editor:sees('i change')
        editor:type('gg0<Tab>s' .. value .. '<CR>')
        editor:sees('1 changed')
        editor:type(':w<CR>')
        editor:sees('No, go on editing')
        editor:answers('y')
        editor:sees('1 row changed in the open')
        editor:is_done()
        editor:type('<C-w>k')
      end
      local function shows(what, value)
        editor:type('gh')
        editor:sees(what .. '  rows: update')
        editor:type(value)
        editor:sees('-- From changed rows of a result')
        local is_undone = editor:screen():find('undone with its transaction', 1, true) ~= nil
        equal(is_undone, what:find('undone') ~= nil)
        editor:type('<Esc>')
        editor:sees_no('-- From changed rows')
      end
      saves('Eva')
      shows('1 open', 'Eva')
      editor:command('Querent rollback')
      editor:sees_no('transaction open')
      shows('1 undone', 'Eva')
      saves('Bo')
      editor:command('Querent commit')
      editor:sees_no('transaction open')
      shows('1 changed', 'Bo')
      -- Whoever closes the terminal leaves it to the engine, which rolls back.
      saves('Mia')
      editor:loses_its_terminal()
      local records = lines_of(path)
      local last = records[#records]
      equal({ last.became, last.sql }, { 'undone', nil })
      assert(records[#records - 1].sql:find("'Mia'", 1, true), vim.inspect(records))
      equal(last.of, records[#records - 1].at)
    end,
  },
  {
    'a refused commit leaves a save undone, and only going back to a savepoint makes its end unknown',
    function()
      local function sql(statement)
        world.querent('run', 'shop', statement)
      end
      sql('drop table if exists part, whole')
      sql('create table whole (id int primary key)')
      sql('create table part (id int primary key, name text, whole int references whole deferrable initially deferred)')
      sql("insert into part values (1, 'Ada')")
      local env, home = world.fresh_home()
      local path = home .. '/history/shop.jsonl'
      local text = 'begin;\nselect id, name from part;\nselect 1 / 0;\ninsert into part values (2, null, 99);\n'
        .. 'savepoint a;\nrollback to a;\ncommit;\n'
      local editor = world.with('shop', text, { env = env, width = 120, height = 40 })
      --- Each statement leaves a line in the history when it is over.
      local function runs(line, outcome)
        local before = vim.uv.fs_stat(path) and #lines_of(path) or 0
        editor:type(line .. 'G<CR>')
        assert(vim.wait(10000, function()
          return vim.uv.fs_stat(path) ~= nil and #lines_of(path) > before
        end, 20), 'line ' .. line .. ' did not run')
        editor:is_done()
        if outcome then
          editor:sees(outcome)
        end
      end
      local function saves(value)
        runs(1, 'transaction open')
        runs(2, 'row 1 ')
        editor:type('<C-w>j')
        editor:sees('i change')
        editor:type('gg0<Tab>s' .. value .. '<CR>')
        editor:sees('1 changed')
        editor:type(':w<CR>')
        editor:sees('No, go on editing')
        editor:answers('y')
        editor:sees('1 row changed in the open')
        editor:is_done()
        editor:type('<C-w>k')
      end
      --- What the file says about the save with this value, and the list too.
      local function became(value, what, shown)
        editor:until_true('return require("querent.buffers").current_session().transaction == "idle"')
        editor:is_done()
        local at, found
        for _, record in ipairs(lines_of(path)) do
          if record.saved and record.sql:find("'" .. value .. "'", 1, true) then
            at = record.at
          elseif at and record.of == at then
            found = record.became
          end
        end
        equal({ value, found }, { value, what })
        editor:type('gh')
        editor:sees('Type to search')
        editor:type(value)
        editor:sees('-- From changed rows of a result')
        editor:sees(shown .. '  rows: update')
        editor:type('<Esc>')
        editor:sees_no('-- From changed rows')
      end
      saves('Eva')
      runs(3, 'transaction failed')
      runs(7, 'nothing was saved')
      became('Eva', 'undone', '1 undone')
      saves('Bo')
      runs(3, 'transaction failed')
      editor:command('Querent commit')
      editor:sees('nothing was saved')
      became('Bo', 'undone', '1 undone')
      saves('Mia')
      runs(4)
      runs(7, 'violates foreign key')
      became('Mia', 'undone', '1 undone')
      saves('Kim')
      runs(5)
      runs(7)
      became('Kim', 'kept', '1 changed')
      saves('Lea')
      runs(5)
      runs(6)
      runs(7)
      became('Lea', 'unknown', 'unknown')
    end,
  },
  {
    'a password in a saved row is not in the history when the word for it is only beside it',
    function()
      local function sql(statement)
        world.querent('run', 'shop', statement)
      end
      sql('drop table if exists settings')
      sql('create table settings (id int primary key, name text, value text, note text)')
      sql([[insert into settings values (1, 'smtp_password', 'geheim1', null), (2, 'color', 'geheim2', null),
        (3, 'it''s */ -- \\ "a" $$ '' api' || chr(10) || 'key', 'geheim3', null), (4, 'size', 'geheim4', 'token'),
        (5, 'long', 'geheim5', repeat('x ', 400)), (6, 'plain', 'old6', null), (7, 'plain', 'old7', 'it''s; select ''a \\')]])
      sql('drop table if exists hints')
      sql('create table hints (id int primary key, value text, password_hint text)')
      sql("insert into hints values (1, 'geheim8', null)")
      local env, home = world.fresh_home()
      local path = home .. '/history/shop.jsonl'
      local all = 'select * from settings order by id'
      local text = {
        "select id, value from settings where name = 'smtp_password'",
        "select id, value from settings where id = 2 and name <> 'password'",
        all,
        'select id, value, password_hint as h from hints',
      }
      local editor = world.with('shop', table.concat(text, ';\n') .. ';\n', { env = env, width = 120 })
      local function opens(line)
        editor:type('<C-w>k' .. line .. 'G<CR>')
        editor:sees('row 1 ')
        editor:is_done()
        editor:type('<C-w>j')
        editor:sees('i change')
      end
      --- Saves what the keys do, and returns the newest entry.
      local function saves(keys)
        local count = #lines_of(path)
        editor:type(keys)
        editor:sees('not saved')
        editor:type(':w<CR>')
        editor:sees('No, go on editing')
        editor:answers('y')
        editor:sees('saved')
        editor:is_done()
        editor:sees_no('not saved')
        editor:sees('i change')
        -- A key that comes with the new rows does nothing.
        vim.wait(300)
        local entries = lines_of(path)
        equal(#entries, count + 1, keys)
        equal(entries[#entries].saved, true)
        return entries[#entries]
      end
      local function is_withheld(entry, what)
        equal({ entry.sql, entry.withheld ~= nil }, { nil, true }, what)
      end
      -- The word is only in the statement of the result.
      for line = 1, 2 do
        opens(line)
        is_withheld(saves('gg<Tab>sgeheimA<CR>'), 'statement ' .. line)
      end
      -- It is in another column of the row, whatever else is there.
      opens(3)
      for _, row in ipairs({ 1, 3, 4, 5 }) do
        is_withheld(saves(row .. 'G0<Tab><Tab>sgeheimB<CR>'), 'row ' .. row)
      end
      -- It was there, and it will be.
      is_withheld(saves('7G0<Tab>stoken<CR>'), 'the new value')
      is_withheld(saves('7G0<Tab>splain<CR>'), 'the old value')
      is_withheld(saves('1Gdd'), 'a deleted row')
      is_withheld(saves('o8<Tab>api_key<Tab>geheimC<CR>'), 'a new row')
      -- One row with it is enough for all of them.
      is_withheld(saves('3G0<Tab><Tab>sgeheimD<CR>5G0<Tab><Tab>snewer<CR>'), 'two rows')
      -- Only the name of a column says it, and only in the table.
      opens(4)
      is_withheld(saves('gg<Tab>sgeheimE<CR>'), 'a column')
      -- Others are kept, whatever signs are in them.
      opens(3)
      editor:sees('old7')
      local row = editor:lua([[return vim.fn.search('old7', 'nw') - 2]])
      local entry = saves(row .. 'G0<Tab><Tab>snewest<CR>')
      assert(entry.sql and entry.sql:find("'newest'", 1, true), vim.inspect(entry))
      for _, name in ipairs(vim.fn.glob(home .. '/**/*', false, true)) do
        if vim.fn.isdirectory(name) == 0 then
          equal(table.concat(vim.fn.readfile(name), '\n'):find('geheim'), nil, name)
        end
      end
    end,
  },
  {
    'a capital letter in what is typed counts',
    function()
      local editor = world.with('shop', "select 'Ada';\nselect 'ada';\nSELECT 3;\n", { env = world.fresh_home() })
      run(editor, 'gg<CR>', '1 row,')
      run(editor, 'j<CR>', "2 select 'ada'")
      run(editor, 'j<CR>', '3 SELECT 3')
      editor:type('gh')
      editor:sees('1 row  SELECT 3')
      editor:type('ada')
      editor:sees_no('1 row  SELECT 3')
      editor:sees("select 'Ada'")
      editor:sees("select 'ada'")
      editor:type('<C-u>SE')
      editor:sees_no("select 'Ada'")
      editor:sees('1 row  SELECT 3')
      -- As in Neovim, one capital letter counts for all that is typed.
      editor:type('<C-u>select A')
      editor:sees("1 row  select 'Ada'")
      editor:sees_no("select 'ada'")
      editor:sees_no('SELECT 3')
      editor:type('<C-u>select a')
      editor:sees("1 row  select 'ada'")
      editor:type('<Esc>')
      editor:sees_no('Type to search')
    end,
  },
  {
    'the name of a connection shows what has run there, also when it is gone',
    function()
      local env = world.fresh_home()
      local editor = world.with('shop', 'SELECT 3;\n', { env = env })
      run(editor, '<CR>', '1 row,')
      local live = world.with('live', 'select 12345;\n', { env = env })
      run(live, '<CR>', '1 row,')
      editor:command('Querent history live')
      editor:sees('History of live')
      editor:sees('1 row  select 12345')
      editor:sees_no('SELECT 3 ')
      editor:type('<Esc>')
      editor:sees_no('Type to search')
      editor:command('Querent history nowhere')
      editor:sees('there is no connection `nowhere`')
      local function completes(line)
        return editor:lua('return vim.fn.getcompletion(..., "cmdline")', line)
      end
      assert(vim.list_contains(completes('Querent history '), 'off'))
      equal(completes('Querent history li'), { 'live' })
      equal(completes('Que history li'), { 'live' })
      equal(completes('1,3Que history li'), { 'live' })
      equal(completes('Querent history off li'), { 'live' })
      equal(completes('Querent history live li'), {})
      -- One that is gone still has its history.
      editor:lua('require("querent.memory").append("history/gone", { at = 1, sql = "select 777" }, 100)')
      equal(completes('Querent history go'), { 'gone' })
      editor:command('Querent history gone')
      editor:sees('select 777')
    end,
  },
  {
    'only the user can read the history, and it holds no password',
    function()
      local env, home = world.fresh_home()
      local text = 'alter role nobody_has_this password \'geheim\';\nselect 7;\n'
      local editor = world.with('shop', text, { env = env })
      run(editor, 'gg<CR>', 'does not exist')
      run(editor, 'j<CR>', '1 row,')
      local path = home .. '/history/shop.jsonl'
      local entries = lines_of(path)
      equal({ entries[1].withheld, entries[1].sql, entries[1].failed }, { 'alter', nil, 'failed' })
      equal(entries[2].sql, 'select 7')
      assert(not table.concat(vim.fn.readfile(path)):find('geheim'))
      editor:type('gh')
      editor:sees('alter ... not kept: it could hold a password')
      editor:type('alter')
      editor:sees_no('select 7  ')
      editor:type('<CR>')
      editor:sees('this statement isn\'t kept')
      equal(vim.uv.fs_stat(path).mode % 512, tonumber('600', 8))
      equal(vim.uv.fs_stat(home .. '/history').mode % 512, tonumber('700', 8))
    end,
  },
  {
    'the first rows of a table and more rows are not in the history',
    function()
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select generate_series(1, 9);\n', { env = env, setup = { max_rows = 5 } })
      run(editor, 'gg<CR>', 'first 5 rows')
      editor:type('<C-w>jM')
      editor:sees('9 rows')
      equal(#lines_of(home .. '/history/shop.jsonl'), 1)
    end,
  },
  {
    'the history can be turned off for one connection and emptied',
    function()
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select 1;\nselect 2;\nselect 3;\n', { env = env })
      run(editor, 'gg<CR>', '1 row,')
      editor:command('Querent history off shop')
      editor:sees('nothing more is written down for shop')
      run(editor, 'j<CR>', '1 row,')
      local path = home .. '/history/shop.jsonl'
      equal(#lines_of(path), 1)
      editor:command('Querent history on shop')
      editor:sees('from now on')
      run(editor, 'j<CR>', '1 row,')
      equal(#lines_of(path), 2)
      editor:command('Querent history clear shop')
      editor:sees('for good')
      editor:answers('y')
      editor:sees('is empty')
      equal(vim.uv.fs_stat(path), nil)
      editor:type('gh')
      editor:sees('Nothing yet.')
    end,
  },
  {
    'a damaged line loses no other, and two Neovims write into one history',
    function()
      local env, home = world.fresh_home()
      local first = world.with('shop', 'select 11;\n', { env = env })
      run(first, '<CR>', '1 row,')
      local file = assert(io.open(home .. '/history/shop.jsonl', 'a'))
      file:write('\n{"at":1,"sql":"sel')
      file:close()
      local second = world.with('shop', 'select 22;\n', { env = env })
      run(second, '<CR>', '1 row,')
      run(first, 'x<CR>', 'syntax error')
      second:type('gh')
      second:sees('select 11')
      second:sees('select 22')
      second:sees('failed  elect 11')
    end,
  },
  {
    'the history stays off for a connection that got another name in a shell',
    function()
      world.add_connection('quiet')
      local env, home = world.fresh_home()
      local editor = world.with('quiet', 'select 1;\n', { env = env })
      editor:command('Querent history off quiet')
      editor:sees('nothing more is written down for quiet')
      world.querent('connection', 'remove', 'quiet', '--yes')
      world.add_connection('silent')
      editor:command('Querent connect silent')
      editor:until_true('return vim.b.querent == "silent"')
      editor:type('<CR>')
      editor:sees('the history of silent is off, because it was off for quiet')
      editor:sees('1 row,')
      equal(vim.uv.fs_stat(home .. '/history/silent.jsonl'), nil)
      -- One that is new later has nothing to do with it.
      world.add_connection('loud')
      editor:command('Querent connect loud')
      editor:until_true('return vim.b.querent == "loud"')
      editor:type('<CR>')
      editor:until_true('return #require("querent.memory").records("history/loud") == 1')
      world.querent('connection', 'remove', 'loud', '--yes')
      editor:type('<CR>')
      editor:sees('there is no connection named `loud`. `gs` chooses another')
      -- In Neovim the wish goes along with the name.
      editor:lua('require("querent.history").rename("silent", "silent2")')
      equal(editor:lua('return require("querent.memory").history().off'), { silent2 = true })
      -- Also when Neovim has never seen both names, and hears of the old one first.
      local other = world.with('shop', 'select 1;\n', { env = world.fresh_home() })
      world.add_connection('soft')
      other:command('Querent history off soft')
      other:sees('nothing more is written down for soft')
      world.querent('connection', 'remove', 'soft', '--yes')
      other:lua('require("querent.async").go(require("querent.connections").load)')
      other:until_true('return require("querent.memory").rules().soft == nil')
      world.add_connection('softer')
      other:command('Querent connect softer')
      other:until_true('return vim.b.querent == "softer"')
      other:type('<CR>')
      other:until_true('return require("querent.memory").history().off.softer == true')
      world.querent('connection', 'remove', 'softer', '--yes')
    end,
  },
  {
    'nothing is written by a statement that has never begun, or that ends after the history was turned off',
    function()
      world.fill()
      local env, home = world.fresh_home()
      local text = 'delete from t where id = 1;\nselect pg_sleep(1);\n'
      local editor = world.with('live', text, { env = env })
      editor:type('<CR>')
      editor:sees('This statement may change')
      editor:answers('<CR>')
      editor:sees('nothing was run')
      editor:type('j<CR>')
      editor:sees('running')
      editor:command('Querent history off live')
      editor:sees('nothing more is written down')
      editor:is_done()
      equal(vim.uv.fs_stat(home .. '/history/live.jsonl'), nil)
      editor:lua('require("querent.history").finish({ connection = "shop", at = 1, sql = "x" }, nil, { code = "stopped" })')
      equal(vim.uv.fs_stat(home .. '/history/shop.jsonl'), nil)
    end,
  },
  {
    'the option turns the history off, and only the beginning of a very long statement is kept',
    function()
      local env, home = world.fresh_home()
      local off = world.with('shop', 'select 1;\n', { env = env, setup = { history = false } })
      run(off, '<CR>', '1 row,')
      equal(vim.uv.fs_stat(home .. '/history'), nil)
      local text = ('select \'%s\' as long;\n'):format(('ä'):rep(60000))
      local editor = world.with('shop', text, { env = env })
      -- A file from a backup that others could read.
      vim.fn.mkdir(home .. '/history', 'p')
      vim.fn.writefile({ '' }, home .. '/history/shop.jsonl')
      vim.uv.fs_chmod(home .. '/history/shop.jsonl', tonumber('644', 8))
      editor:type('gg<CR>')
      editor:until_true('return #require("querent.memory").records("history/shop") == 1')
      local entry = lines_of(home .. '/history/shop.jsonl')[1]
      equal(entry.length, #text - 2)
      assert(#entry.sql < 1100, #entry.sql)
      equal(vim.uv.fs_stat(home .. '/history/shop.jsonl').mode % 512, tonumber('600', 8))
      editor:type('gh')
      editor:sees('Only this beginning was kept')
      editor:type('<CR>')
      editor:sees('only the beginning of this statement was kept')
    end,
  },
  {
    'what still runs when Neovim ends is in the history',
    function()
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select pg_sleep(30);\n', { env = env })
      editor:type('<CR>')
      editor:sees('running')
      editor:command('qall!')
      assert(editor:has_ended())
      local entry = lines_of(home .. '/history/shop.jsonl')[1]
      equal({ entry.sql, entry.failed }, { 'select pg_sleep(30)', 'unknown' })
    end,
  },
  {
    'emptying takes the older file too, and a new name loses nothing when the disk is full',
    function()
      local env, home = world.fresh_home()
      local editor = world.editor({ env = env })
      local function names()
        return vim.fn.sort(vim.fn.readdir(home .. '/history'))
      end
      editor:lua([[
        local memory = require('querent.memory')
        for _, name in ipairs({ 'a', 'b' }) do
          memory.append('history/' .. name, { at = 1, sql = 'old ' .. name }, 100)
          local path = memory.folder() .. '/history/' .. name .. '.jsonl'
          vim.uv.fs_rename(path, path .. '.1')
          memory.append('history/' .. name, { at = 2, sql = 'new ' .. name }, 100)
        end
      ]])
      equal(#names(), 4)
      local problem = editor:lua([[
        local write = vim.uv.fs_write
        vim.uv.fs_write = function() return nil, 'ENOSPC: no space left on device' end
        local problem = require('querent.memory').rename_log('history/a', 'history/b')
        vim.uv.fs_write = write
        return problem
      ]])
      equal(problem, 'ENOSPC: no space left on device')
      equal(#names(), 4)
      equal(editor:lua('return require("querent.memory").rename_log("history/a", "history/b") == nil'), true)
      equal(names(), { 'b.jsonl', 'b.jsonl.1' })
      equal(editor:lua('return #require("querent.memory").records("history/b")'), 4)
      editor:lua('require("querent.memory").delete_log("history/b")')
      equal(names(), {})
    end,
  },
  {
    'the first click in the history only chooses, and the place is that of the cursor when it opened',
    function()
      local env = world.fresh_home()
      local options = { env = env, before = 'vim.o.mouse = "a"' }
      local editor = world.with('shop', 'select 1;\n\nselect 2;\n\nselect 3;\n', options)
      run(editor, 'gg<CR>', '1 row,')
      editor:type('gh')
      editor:sees('1 row  select 1')
      editor:lua('for _, w in ipairs(vim.api.nvim_list_wins()) do if vim.api.nvim_win_get_config(w).relative == "" then pcall(vim.api.nvim_win_set_cursor, w, { 5, 0 }) end end')
      editor:click('1 row  select 1')
      vim.wait(200)
      editor:sees('Type to search')
      editor:click('1 row  select 1')
      editor:sees_no('Type to search')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 7')
      equal(buffer_of(editor), 'select 1;\n\nselect 1;\n\nselect 2;\n\nselect 3;')
    end,
  },
  {
    'the history, the list of files and the keys work in a file without a connection',
    function()
      local env = world.fresh_home()
      local first = world.with('shop', 'select 1;\n', { env = env })
      run(first, '<CR>', '1 row,')
      local editor = world.editor({ env = env, file = world.file('bare.sql', 'select 2;\n') })
      editor:sees('no connection')
      editor:type('gh')
      editor:sees('1 row  select 1')
      editor:type('nowhere')
      editor:sees('No statement has this in it.')
      editor:type('<Esc>')
      -- As a terminal sends Cmd-E, also while typing.
      editor:type('i')
      editor:sends('\27[101;9u')
      vim.wait(100)
      editor:sees('Type to search')
      -- The first one leads back to typing.
      editor:keys('<Esc>')
      editor:sees_no('Type to search')
      editor:sees('-- INSERT --')
      vim.wait(100)
      editor:type('<Esc>gb')
      editor:sees('Files with a connection')
      editor:type('<Esc>g?')
      editor:sees('Run the statement under the cursor')
      editor:type('q')
      equal(buffer_of(editor), 'select 2;')
    end,
  },
  {
    'several Neovims lose nothing of each other when the history begins a new file',
    function()
      local _, home = world.fresh_home()
      local script = world.file('append.lua', [[
        package.path = arg[1] .. '/lua/?.lua;' .. package.path
        local memory = require('querent.memory')
        for number = 1, 600 do
          assert(not memory.append('history/many', { who = arg[2], number = number }, 300))
          vim.wait(3)
        end
        -- Until the last look whether there are enough lines.
        vim.wait(1200)
      ]])
      local writers = {}
      for number = 1, 4 do
        writers[number] = vim.system(
          { vim.v.progpath, '--clean', '--headless', '-l', script, world.root, tostring(number) },
          { env = { XDG_STATE_HOME = vim.fs.dirname(vim.fs.dirname(home)) }, text = true }
        )
      end
      for _, writer in ipairs(writers) do
        local answer = writer:wait()
        equal(answer.code, 0, answer.stderr)
      end
      local lines = {}
      for _, name in ipairs({ 'many.jsonl.1', 'many.jsonl' }) do
        if vim.uv.fs_stat(home .. '/history/' .. name) then
          vim.list_extend(lines, lines_of(home .. '/history/' .. name))
        end
      end
      assert(#lines >= 300, #lines)
      assert(#lines < 2400, 'no line has gone')
      -- Of each one, the last lines are there without a gap.
      local expected = {}
      for _, line in ipairs(lines) do
        if expected[line.who] then
          equal(line.number, expected[line.who], 'number of ' .. line.who)
        end
        expected[line.who] = line.number + 1
      end
      equal(expected, { ['1'] = 601, ['2'] = 601, ['3'] = 601, ['4'] = 601 })
    end,
  },
  {
    'a block of oracle keeps its slash and gets no second semicolon',
    function()
      world.add_lines('orablock', {
        'kind = "oracle"',
        'host = "127.0.0.1"',
        'port = 15219',
        'database = "querent"',
        'user = "querent"',
        'password = "querent"',
      })
      local editor = world.with('orablock', 'begin\n  null;\nend;\n/\n', { env = world.fresh_home() })
      run(editor, 'gg<CR>', 'done')
      editor:type('gh')
      editor:sees('done  begin null; end;')
      editor:type('<CR>')
      editor:until_true('return vim.api.nvim_buf_line_count(0) > 4')
      equal(buffer_of(editor), 'begin\n  null;\nend;\n/\n\nbegin\n  null;\nend;')
    end,
  },
  {
    'in redis, a command comes back as a line of its own',
    function()
      world.add_lines('keys', { 'kind = "redis"', 'host = "127.0.0.1"', 'port = 63799', 'user = "default"', 'password = "querent"' })
      local editor = world.with('keys', 'exists nobody:has?this\nauth geheim\ndbsize\n', { env = world.fresh_home() })
      run(editor, 'gg<CR>', '1 row,')
      editor:type('j<CR>')
      editor:sees('failed')
      run(editor, 'j<CR>', '1 row,')
      editor:type('gggh')
      editor:sees('exists nobody:has?this')
      editor:sees('dbsize')
      editor:sees_no('auth geheim   ')
      equal(editor:lua('return #require("querent.memory").records("history/keys")'), 3)
      editor:type('exists<CR>')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 4')
      equal(buffer_of(editor), 'exists nobody:has?this\nexists nobody:has?this\nauth geheim\ndbsize')
    end,
  },
  {
    'without a file, a statement of the history goes into the console of its connection',
    function()
      local env = world.fresh_home()
      local editor = world.with('live', 'select 5;\n', { env = env })
      run(editor, '<CR>', '1 row,')
      local other = world.editor({ env = env })
      other:command('Querent history')
      other:sees('select 5')
      other:type('<CR>')
      other:sees('PRODUCTION live')
      other:until_true('return vim.b.querent == "live"')
      other:until_true('return vim.api.nvim_get_current_line() == "select 5;"')
    end,
  },
}
