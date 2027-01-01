--- Values for parameters, and running while typing.
local world = require('world')
local equal = world.equal

local function sql_of(editor)
  editor:is_done()
  local result = editor:result()
  return result and result.sql
end

--- The lines of a connection to one of the servers for tests.
local function server(kind, port)
  return {
    ('kind = "%s"'):format(kind),
    'host = "127.0.0.1"',
    'port = ' .. port,
    'database = "querent"',
    'user = "querent"',
    'password = "querent"',
  }
end

--- Runs a statement with a number and a text for its two parameters.
local function takes_values(name, lines, statement)
  world.add_lines(name, lines)
  local editor = world.with(name, statement, { env = world.fresh_home() })
  editor:type('<CR>')
  editor:sees('Values for ' .. name)
  vim.wait(400)
  editor:type('41<CR>it\'s a \\<CR>')
  editor:sees('1 row,')
  editor:is_done()
  equal(editor:result().row, { '42', 'it\'s a \\' }, name)
  return editor
end

return {
  {
    'one window asks for all values and shows the statement as it will run',
    function()
      world.fill()
      local text = 'select * from t\nwhere id > :low and id < :high\n  or id = :low;\n'
      local editor = world.with('shop', text, { env = world.fresh_home() })
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:type('3')
      editor:sees('where id > 3 and id < :high')
      editor:sees('or id = 3')
      editor:type('<CR>=2 * 3')
      editor:sees('id < (2 * 3)')
      editor:type('<CR>')
      editor:sees('3 rows')
      equal(sql_of(editor), 'select * from t\nwhere id > 3 and id < (2 * 3)\n  or id = 3')
      equal(editor:lua('return vim.api.nvim_get_mode().mode'), 'n')
      -- The next time, Enter takes what was typed before.
      editor:type('<CR>')
      editor:sees('as last time')
      editor:sees('id < (2 * 3)')
      vim.wait(400)
      editor:type('5<CR><CR>')
      editor:until_true([[
        local tab = require('querent.buffers').current_session().current
        return tab.sql:find('id > 5 and id < %(2 %* 3%)') ~= nil
      ]])
    end,
  },
  {
    'a text stays a text, whatever is in it',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t where id::text = ?;\n', { env = world.fresh_home() })
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:type('1\' or true --')
      editor:sees('where id::text = \'1\'\' or true --\'')
      editor:type('<CR>')
      editor:sees('0 rows changed')
      equal(world.count(), 10)
    end,
  },
  {
    'nothing runs without a value, with a wrong one, or after Esc',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t where id = $1;\n', { env = world.fresh_home() })
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:type('<CR>')
      editor:sees('no value yet')
      editor:type('=1; delete from t')
      editor:type('<CR>')
      editor:sees('A value can\'t have a `;`.')
      editor:type('<Esc>')
      editor:sees('nothing was run')
      editor:is_done()
      equal(world.count(), 10)
      -- Enter twice in a row hasn't read anything.
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:type('1<CR>')
      editor:sees('1 row changed')
      editor:sees('$1 = 1')
      editor:keys('<CR><CR>')
      editor:sees('as last time')
      -- Blanks hide what was typed the last time, so they don't stand for it.
      vim.wait(400)
      -- The preview of the last blank comes after Enter, and doesn't take away what that has said.
      editor:lua([[
        local client = require('querent.client')
        local send = client.send
        client.send = function(method, params, options, done)
          return send(method, params, options, method ~= 'querent/fill' and done or function(...)
            local answer = { ... }
            vim.defer_fn(function() done(unpack(answer)) end, 300)
          end)
        end
      ]])
      editor:type('  <CR>')
      editor:sees('no value yet')
      vim.wait(600)
      editor:sees('no value yet')
      editor:keys('<C-u>')
      editor:sees('as last time')
      editor:type('<Esc>')
      editor:sees('nothing was run')
      equal(world.count(), 9)
    end,
  },
  {
    'a file can be closed while its window of the values or the history is open',
    function()
      local editor, name = world.with('shop', 'select :id + 1 as n;\n', { env = world.fresh_home() })
      local close = 'for _, b in ipairs(vim.api.nvim_list_bufs()) do'
        .. ' if vim.b[b].querent then vim.cmd.bdelete({ b, bang = true }) end end'
      for _, keys in ipairs({ '1<CR>', '<Esc>' }) do
        editor:type('<CR>')
        editor:sees('Values for shop')
        vim.wait(400)
        editor:lua(close)
        editor:type(keys)
        editor:sees_no('Values for shop')
        vim.wait(400)
        equal(editor:lua('return vim.api.nvim_get_mode().mode'), 'n')
        editor:command('edit ' .. world.folder .. '/files/' .. name)
        editor:sees('select :id')
        editor:is_done()
      end
      editor:type('gh')
      editor:sees('Type to search')
      editor:lua(close)
      editor:type('<Esc>')
      editor:sees_no('Type to search')
      local messages = editor:lua('return vim.fn.execute("messages")')
      equal(messages:find('Invalid') or messages:find('Error'), nil, messages)
    end,
  },
  {
    'the question on production, the history and the error have the finished statement',
    function()
      world.fill()
      local env, home = world.fresh_home()
      local text = 'delete from t\nwhere id = :id; select :\'word\', nope\n'
      local editor = world.with('live', text, { env = env })
      editor:type('<CR>')
      editor:sees('Values for live')
      vim.wait(400)
      editor:type('4<CR>')
      editor:sees('This statement may change the production database')
      editor:sees('  where id = 4')
      editor:answers('y')
      editor:sees('1 row changed')
      editor:is_done()
      local lines = vim.fn.readfile(home .. '/history/live.jsonl')
      equal(vim.json.decode(lines[#lines]).sql, 'delete from t\nwhere id = 4')
      -- The value is longer than its parameter, and the mark is still at the right place.
      editor:type('j$<CR>')
      editor:sees('Values for live')
      vim.wait(400)
      editor:type('something long<CR>')
      editor:sees('select \'something long\', nope')
      editor:until_true([[
        local tab = require('querent.buffers').current_session().current
        return tab.kind == 'error' and tab.where() == 1
      ]])
      -- The one of the run, and not that of the language server, which knows only the file.
      local column = editor:lua([[
        for _, its in ipairs(vim.diagnostic.get(0)) do
          if its.message:find('column "nope" does not exist', 1, true) then return its.col end
        end
      ]])
      equal(column, #'where id = :id; select :\'word\', ')
    end,
  },
  {
    'what is typed right behind the key is the value',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t where id = :id;\n', { env = world.fresh_home() })
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:type('3<CR>')
      editor:sees('1 row changed')
      editor:is_done()
      -- All at once, as nobody can be faster.
      editor:keys('<CR>10')
      editor:sees('where id = 10 ')
      equal(world.count(), 9)
      vim.wait(300)
      editor:type('<CR>')
      editor:sees(':id = 10')
      equal(world.count(), 8)
      equal(editor:result().sql, 'delete from t where id = 10')
    end,
  },
  {
    'a click goes to a value, and none leaves the window',
    function()
      local text = 'select :first, :second;\n'
      local editor = world.with('shop', text, { env = world.fresh_home(), before = 'vim.o.mouse = "a"' })
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:type('one')
      editor:click('│ :second', 3)
      editor:type('two')
      editor:sees('select \'one\', \'two\'')
      for _, text in ipairs({ 'Values for shop', 'Text gets its quotes', 'select \'one\'', 'g? keys' }) do
        editor:click(text)
        vim.wait(50)
      end
      editor:type('2')
      editor:sees('select \'one\', \'two2\'')
      editor:click('│ :first', 3)
      editor:type('1')
      editor:sees('select \'one1\', \'two2\'')
      equal(editor:lua('return vim.api.nvim_buf_get_lines(vim.fn.bufnr("sql"), 0, -1, false)'), { 'select :first, :second;' })
    end,
  },
  {
    'the same statement with other values takes its tab, unless that is kept or has changes',
    function()
      local editor = world.with('shop', 'select * from customers where id = :id;\n', { env = world.fresh_home() })
      local function run(value)
        editor:type('<CR>')
        editor:sees('Values for shop')
        vim.wait(400)
        editor:type(value .. '<CR>')
        editor:sees('customers … ' .. value)
        editor:is_done()
      end
      local function count()
        return editor:lua('return #require("querent.buffers").current_session().tabs')
      end
      run('1')
      run('2')
      equal(count(), 1)
      editor:type('<C-w>jgp<C-w>k')
      run('3')
      equal(count(), 2)
      editor:type('<C-w>jgg')
      editor:sees('i change')
      editor:type('<Tab>gn')
      editor:sees('not saved')
      editor:type('<C-w>k')
      run('1')
      equal(count(), 3)
      equal(editor:lua([[
        return vim.tbl_map(function(tab) return tab.unsaved end, require('querent.buffers').current_session().tabs)
      ]]), { 0, 1, 0 })
    end,
  },
  {
    'the values of yesterday are suggested, but none of a statement that isn\'t kept',
    function()
      local env = world.fresh_home()
      local text = 'select :word, ?;\nselect :password, 1;\n'
      local first = world.with('shop', text, { env = env })
      first:type('<CR>')
      first:sees('Values for shop')
      vim.wait(400)
      first:type('blue<CR>7<CR>')
      first:sees('1 row,')
      first:is_done()
      first:type('j<CR>')
      first:sees('Values for shop')
      vim.wait(400)
      first:type('geheim<CR>')
      first:until_true('return require("querent.buffers").current_session().order == nil')
      -- Not even in this Neovim.
      first:type('<CR>')
      first:sees(':password')
      first:sees_no('as last time')
      vim.wait(400)
      first:type('<Esc>')
      first:command('qall!')
      assert(first:has_ended())
      local second = world.with('shop', text, { env = env })
      second:type('<CR>')
      second:sees('blue   as last time')
      vim.wait(400)
      second:type('<CR><CR>')
      second:sees('1 row,')
      equal(second:result().sql, 'select \'blue\', 7')
    end,
  },
  {
    'nothing runs when the connection has changed while the window was open',
    function()
      world.fill()
      world.add_connection('changing')
      local editor = world.with('changing', 'delete from t where id = :id;\n', { env = world.fresh_home() })
      editor:type('<CR>')
      editor:sees('Values for changing')
      vim.wait(400)
      world.edit_connection('changing', 'production = true')
      editor:type('1<CR>')
      editor:sees('has just been changed, so nothing was run')
      equal(world.count(), 10)
    end,
  },
  {
    'a backslash is refused where a server of mysql would keep two of them',
    function()
      world.add_lines('slash', server('mysql', 33069))
      local text = 'select :a as a;\nset sql_mode = \'NO_BACKSLASH_ESCAPES\';\n'
      local editor = world.with('slash', text, { env = world.fresh_home() })
      local function run(outcome)
        editor:type('gg<CR>')
        editor:sees('Values for slash')
        vim.wait(400)
        editor:type('C:\\dir<CR>')
        editor:sees(outcome)
        editor:is_done()
      end
      run('1 row,')
      equal(editor:result().row, { 'C:\\dir' })
      editor:type('j<CR>')
      editor:sees('done,')
      editor:is_done()
      run('NO_BACKSLASH_ESCAPES` in its `sql_mode`')
    end,
  },
  {
    'the window says where one is among many values, and how several go into one',
    function()
      local names = {}
      for number = 1, 12 do
        names[number] = ':p' .. number
      end
      local text = 'select 1 where 1 in (:list);\nselect ' .. table.concat(names, ', ') .. ';\n'
      local editor = world.with('shop', text, { env = world.fresh_home(), height = 24 })
      editor:type('<CR>')
      editor:sees('Several values: =\'SE\', \'TR\' or =1, 2')
      vim.wait(400)
      editor:type('1, 2')
      editor:sees('This is one text.')
      editor:type('<C-u>=1, 2<C-j>')
      editor:sees('1 row,')
      editor:is_done()
      editor:type('j<CR>')
      editor:sees('Values for shop, 1 of 12')
      vim.wait(400)
      editor:type('<Down><Down>')
      editor:sees('Values for shop, 3 of 12')
      editor:type('<Esc>')
    end,
  },
  {
    'a whole file has one window, in which the same name is one field',
    function()
      world.fill()
      local text = 'delete from t where id = :id;\ninsert into t values (?), (:id);\n'
      local editor = world.with('shop', text, { env = world.fresh_home() })
      editor:type('g<CR>')
      editor:sees('? in statement 2')
      vim.wait(400)
      editor:type('7<CR>')
      editor:sees('insert into t values (?), (7)')
      editor:type('70<CR>')
      editor:sees('2 rows changed')
      editor:is_done()
      equal(world.count(), 11)
    end,
  },
  {
    'what is typed behind Enter is no part of the value, which is the one that ran',
    function()
      local editor = world.with('shop', 'select :a + 1 as next;\n', { env = world.fresh_home() })
      editor:type('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:keys('5<CR>77')
      editor:sees('1 row,')
      editor:sees(':a = 5')
      equal(editor:screen():find(':a = 57', 1, true), nil)
      editor:type('<Esc>')
      editor:is_done()
      editor:type('<CR>')
      editor:sees('Values for shop')
      editor:sees('select 5 + 1 as next')
      editor:type('<Esc>')
    end,
  },
  {
    'typing on after the key gives no value and spoils no text',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t where id = :id;\nabc\n', { env = world.fresh_home() })
      editor:type('A')
      -- Right behind another key, as on a busy computer, it would count as pasted.
      editor:until_true([[return vim.api.nvim_get_mode().mode == 'i']])
      editor:keys('<C-j>')
      editor:sees('Values for shop')
      -- Faster than anybody could read.
      for _, key in ipairs({ '7', '7', '<CR>', '<CR>' }) do
        editor:keys(key)
        vim.wait(30)
      end
      editor:sees('What you typed came too early')
      vim.wait(500)
      editor:sees('Values for shop')
      editor:type('7')
      editor:sees('where id = 7 ')
      editor:type('<CR>')
      editor:sees('1 row changed')
      equal(world.count(), 9)
      -- With a list of completion open, all keys at once.
      editor:type('<Esc>Gccselect * from cust')
      editor:until_true('return vim.fn.pumvisible() == 1')
      vim.wait(50)
      editor:keys('<C-j>')
      vim.wait(30)
      editor:keys('omers')
      editor:until_true('return vim.api.nvim_get_current_line() == "select * from customers"')
      editor:sees('relation "cust" does not exist')
      -- The new word can have a list of its own. Without one, the old list goes and stays away.
      editor:type('<Esc>Gccselect * from cust')
      editor:until_true('return vim.fn.pumvisible() == 1')
      vim.wait(50)
      editor:keys('<C-j>')
      editor:until_true('return vim.fn.pumvisible() == 0')
      equal(editor:lua('return vim.api.nvim_get_current_line()'), 'select * from cust')
    end,
  },
  {
    'sqlite has its own parameters and gets its own texts',
    function()
      local lines = { 'kind = "sqlite"', ('database = "%s/p.db"'):format(world.folder), '[options]', 'create = "true"' }
      takes_values('lite', lines, 'select @a + 1 as n, $b as w;\n')
    end,
  },
  {
    'mysql has its own parameters and gets its own texts',
    function()
      takes_values('my', server('mysql', 33069), 'select ? + 1 as n, :b as w;\n')
    end,
  },
  {
    'oracle has its own parameters, gets its own texts and a hint for a date',
    function()
      local editor = takes_values('ora', server('oracle', 15219), 'select :a + 1 as n, :B as w from dual;\n')
      editor:type('<CR>')
      editor:sees('Values for ora')
      vim.wait(400)
      editor:type('2026-01-15')
      editor:sees('=date \'2026-01-15\' is a date.')
      editor:type('<Esc>')
    end,
  },
  {
    'pasted line breaks run nothing, and an entry that was chosen stays in the text',
    function()
      world.fill()
      local editor = world.with('shop', '\n', { env = world.fresh_home(), setup = { ask_without_where = false } })
      -- Without bracketed paste, a terminal sends the letters and line feeds as they are.
      editor:type('i')
      editor:sends('delete from t where id > 2\n  and id < 4;\n')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 3')
      vim.wait(300)
      equal(world.count(), 10)
      equal(editor:lua('return vim.trim(vim.fn.getline(2))'), 'and id < 4;')
      editor:type('<Esc>:%d<CR>iselect * from c')
      editor:until_true('return vim.fn.pumvisible() == 1')
      editor:type('<C-n>')
      editor:until_true('return vim.api.nvim_get_current_line() ~= "select * from c"')
      local line = editor:lua('return vim.api.nvim_get_current_line()')
      editor:keys('<C-j>')
      editor:until_true('return require("querent.buffers").current_session().current ~= nil')
      editor:is_done()
      equal(editor:result().sql, line)
      equal(editor:lua('return vim.api.nvim_get_current_line()'), line)
      -- What follows in the paste comes while the list is open. It takes nothing from there.
      editor:type('<Esc>:%d<CR>iselect * from cust')
      editor:until_true('return vim.fn.pumvisible() == 1')
      vim.wait(50)
      editor:sends('\nwhere id = 1')
      editor:until_true('return vim.api.nvim_get_current_line():find("id = 1", 1, true) ~= nil')
      equal(editor:lua('return vim.fn.getline(1)'), 'select * from cust')
      equal(editor:lua('return vim.trim(vim.fn.getline(2))'), 'where id = 1')
    end,
  },
  {
    'after a question while typing, typing goes on',
    function()
      local editor = world.with('live', '\n', { env = world.fresh_home() })
      editor:type('idelete from orders where id = 0')
      editor:until_true('return vim.api.nvim_get_current_line() == "delete from orders where id = 0"')
      editor:keys('<C-j>')
      editor:sees('This statement may change')
      editor:answers('<CR>')
      editor:sees_no('This statement may change')
      editor:type('0')
      editor:until_true('return vim.api.nvim_get_current_line() == "delete from orders where id = 00"')
      equal(editor:lua('return vim.api.nvim_get_mode().mode:sub(1, 1)'), 'i')
    end,
  },
  {
    'the statement runs while typing and typing goes on',
    function()
      local editor = world.with('shop', '\n', { env = world.fresh_home() })
      editor:type('iselect 4')
      editor:until_true('return vim.api.nvim_get_current_line() == "select 4"')
      editor:keys('<C-j>')
      editor:sees('1 row,')
      editor:type('2')
      -- What a terminal sends for Ctrl-Enter, in both of the ways that Neovim asks for.
      editor:sends('\27[13;5u')
      editor:until_true('local t = require("querent.buffers").current_session().current return t.sql == "select 42"')
      editor:type(', 5')
      editor:sends('\27[27;5;13~')
      editor:until_true('local t = require("querent.buffers").current_session().current return t.sql == "select 42, 5"')
      equal(
        editor:lua('return { vim.api.nvim_get_mode().mode:sub(1, 1), vim.api.nvim_buf_get_lines(0, 0, -1, false) }'),
        { 'i', { 'select 42, 5' } }
      )
    end,
  },
}
