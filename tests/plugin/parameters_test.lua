--- Values for parameters, and running while typing.
local world = require('world')
local equal = world.equal

local function sql_of(editor)
  editor:is_done()
  local result = editor:result()
  return result and result.sql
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
      editor:keys('<CR><CR>')
      editor:sees('as last time')
      editor:type('<Esc>')
      editor:sees('nothing was run')
      equal(world.count(), 9)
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
        return tab.kind == 'error' and tab.line == 1
      ]])
      local column = editor:lua([[
        for _, its in ipairs(vim.diagnostic.get(0)) do
          if its.message:find('nope') then return its.col end
        end
      ]])
      equal(column, #'where id = :id; select :\'word\', ')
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
    'typing on after the key gives no value and spoils no text',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t where id = :id;\nabc\n', { env = world.fresh_home() })
      editor:type('A')
      editor:keys('<C-j>')
      editor:sees('Values for shop')
      -- Faster than anybody could read.
      for _, key in ipairs({ '7', '7', '<CR>', '<CR>' }) do
        editor:keys(key)
        vim.wait(30)
      end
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
      editor:keys('<C-j>omers')
      editor:until_true('return vim.api.nvim_get_current_line() == "select * from customers"')
      editor:sees('relation "cust" does not exist')
    end,
  },
  {
    'each database has its own parameters and gets its own texts',
    function()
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
      world.add_lines('lite', { 'kind = "sqlite"', ('database = "%s/p.db"'):format(world.folder), '[options]', 'create = "true"' })
      world.add_lines('my', server('mysql', 33069))
      world.add_lines('ora', server('oracle', 15219))
      for name, statement in pairs({
        lite = 'select @a + 1 as n, $b as w',
        my = 'select ? + 1 as n, :b as w',
        ora = 'select :a + 1 as n, :B as w from dual',
      }) do
        local editor = world.with(name, statement .. ';\n', { env = world.fresh_home() })
        editor:type('<CR>')
        editor:sees('Values for ' .. name)
        vim.wait(400)
        editor:type('41<CR>it\'s a \\<CR>')
        editor:sees('1 row,')
        editor:is_done()
        equal(editor:result().row, { '42', 'it\'s a \\' }, name)
      end
    end,
  },
  {
    'the statement runs while typing and typing goes on',
    function()
      local editor = world.with('shop', '\n', { env = world.fresh_home() })
      editor:type('iselect 4')
      editor:keys('<C-j>')
      editor:sees('1 row,')
      editor:type('2')
      -- What a terminal sends for Ctrl-Enter, in both of the ways that Neovim asks for.
      vim.fn.chansend(editor.job, '\27[13;5u')
      editor:until_true('local t = require("querent.buffers").current_session().current return t.sql == "select 42"')
      editor:type(', 5')
      vim.fn.chansend(editor.job, '\27[27;5;13~')
      editor:until_true('local t = require("querent.buffers").current_session().current return t.sql == "select 42, 5"')
      equal(
        editor:lua('return { vim.api.nvim_get_mode().mode:sub(1, 1), vim.api.nvim_buf_get_lines(0, 0, -1, false) }'),
        { 'i', { 'select 42, 5' } }
      )
    end,
  },
}
