--- The window with results.
local world = require('world')
local equal = world.equal

local function rows_of(sql, options)
  local file = world.file(('rows%d.sql'):format(vim.uv.hrtime() % 1000000), sql)
  local editor = world.editor(vim.tbl_extend('keep', options or {}, { file = file }))
  editor:command('Querent connect shop')
  editor:sees('.sql shop')
  editor:keys('<CR>')
  editor:sees('row 1 ')
  editor:keys('<C-w>j')
  return editor
end

return {
  {
    'null and an empty text and the word null look different',
    function()
      local editor = rows_of('select * from customers order by id;\n')
      editor:sees(' id │ name  │ email           │ city')
      editor:sees('  1 │ Ada   │ ada@example.com │ <null>')
      editor:sees('  2 │ Grace │                 │ null')
      editor:sees('  3 │ Åsa   │ asa@example.com │ Malmö')
    end,
  },
  {
    'the names of the columns stay while scrolling',
    function()
      local editor = rows_of('select g as number, repeat(\'x\', 200) as wide, g * 2 as last from generate_series(1, 9000) g;\n')
      editor:sees('first 5,000 rows, there are more')
      editor:keys('G')
      editor:sees(' 5000 │ xxx')
      editor:sees(' number │ wide')
      editor:keys('$')
      editor:sees('10000')
      editor:sees('last')
      editor:keys('gg0')
      editor:sees('     1 │ xxx')
    end,
  },
  {
    'more gets the other rows',
    function()
      local editor = rows_of('select g, md5(g::text) from generate_series(1, 30000) g;\n')
      editor:keys('M')
      editor:sees('30,000 rows')
      editor:keys('G')
      editor:sees(' 30000 │ ')
    end,
  },
  {
    'enter shows a value in full and formats json',
    function()
      local editor = rows_of('select detail from orders limit 1;\n')
      editor:keys('<CR>')
      editor:sees('    2.50')
      editor:keys('q')
      editor:sees_no('    2.50')
    end,
  },
  {
    'copying gives the exact values',
    function()
      local editor = rows_of('select id, name, city from customers order by id;\n')
      local function copied(keys, wanted)
        editor:lua('_G.copied = nil')
        editor:keys(keys)
        editor:until_true('return _G.copied ~= nil')
        equal(editor:lua('return _G.copied'), wanted, keys)
      end
      copied('jyc', '2')
      copied('yy', '2,Grace,null\n')
      copied(':Querent copy csv<CR>', 'id,name,city\n1,Ada,\n2,Grace,null\n3,Åsa,Malmö\n')
      copied(
        ':Querent copy json<CR>',
        '[\n  {"id": 1, "name": "Ada", "city": null},\n  {"id": 2, "name": "Grace", "city": "null"},\n  {"id": 3, "name": "Åsa", "city": "Malmö"}\n]\n'
      )
      editor:keys('ggVj')
      editor:keys('Y')
      editor:sees('These 2 rows as CSV')
      copied('<CR>', 'id,name,city\n1,Ada,\n2,Grace,null\n')
    end,
  },
  {
    'each run is a tab and only kept ones stay',
    function()
      local lines = {}
      for number = 1, 13 do
        lines[number] = ('select %d as n%d;'):format(number, number)
      end
      local editor = rows_of(table.concat(lines, '\n') .. '\n', { width = 200 })
      editor:keys('gp')
      editor:sees('1 • select 1 as n1')
      editor:keys('<C-w>k')
      editor:keys('g<CR>')
      editor:sees('statement 13 of 13')
      equal(
        editor:lua([[return vim.tbl_map(function(tab) return tab.title end, require('querent.buffers').current_session().tabs)]]),
        {
          'select 1 as n1',
          'select 4 as n4',
          'select 5 as n5',
          'select 6 as n6',
          'select 7 as n7',
          'select 8 as n8',
          'select 9 as n9',
          'select 10 as n10',
          'select 11 as n11',
          'select 12 as n12',
          'select 13 as n13',
        }
      )
      editor:keys('<C-w>j')
      editor:keys('H')
      editor:sees('statement 12 of 13')
      editor:keys('1gb')
      editor:sees(' n1  ')
      editor:keys('gX')
      editor:sees('you keep this result')
      editor:keys('gpgX')
      editor:sees_no('• select 1')
    end,
  },
  {
    'a closed tab is released in the engine',
    function()
      local editor = rows_of('select 1;\n')
      local id = editor:lua([[return require('querent.buffers').current_session().tabs[1].id]])
      editor:keys('gX')
      editor:sees_no('row 1 ')
      editor:lua(
        [[
          local id = ...
          require('querent.async').go(function()
            local _, err = require('querent.client').request('querent/rows', { result = id, offset = 0, limit = 1 })
            _G.answer = err and err.code
          end)
        ]],
        id
      )
      editor:until_true('return _G.answer == require("querent.client").NOT_FOUND')
    end,
  },
  {
    'an answer that arrives while a result is being deleted does not bring it back',
    function()
      local editor = world.with('shop', 'select 5 as five;\n')
      for _, how in ipairs({ 'bwipeout', 'bdelete' }) do
        editor:keys('<CR>')
        editor:sees('row 1 · five')
        editor:is_done()
        editor:goes_to_results()
        editor:lua(
          [[
            local results = require('querent.results')
            local tab = require('querent.session').all[1].current
            -- Neovim does this after the buffer has gone and before the plugin looks for it.
            vim.schedule(function()
              results.show_info(tab)
            end)
            vim.cmd(...)
          ]],
          how
        )
        editor:until_true([[return #require('querent.session').all[1].tabs == 0]])
        editor:sees_no('row 1 · five')
        equal(editor:lua([[return vim.fn.execute('messages'):find('stack traceback') == nil]]), true)
      end
    end,
  },
  {
    'a deleted result leaves the file working',
    function()
      for _, how in ipairs({ 'bwipeout', 'bdelete' }) do
        local editor = world.with('shop', 'begin;\nselect 5 as five;\n')
        editor:keys('<CR>')
        editor:sees('transaction open')
        editor:is_done()
        editor:keys('<C-w>j')
        editor:command(how)
        editor:until_true([[return #require('querent.session').all[1].tabs == 0]])
        editor:command('Querent rollback')
        editor:sees('the changes are undone')
        editor:keys('2G<CR>')
        editor:sees('row 1 · five')
        editor:keys('<C-w>j')
        editor:command(how)
        editor:until_true([[return #require('querent.session').all[1].tabs == 0]])
        editor:command('Querent results')
        editor:sees('nothing has run here yet')
        equal(editor:lua([[return vim.fn.execute('messages'):find('stack traceback') == nil]]), true)
        world.close_all()
      end
    end,
  },
  {
    'the same statement takes the place of its last tab unless that is kept',
    function()
      local editor = world.with('shop', 'select 1 as one;\nselect 2 as two;\n')
      local function titles()
        editor:is_done()
        return editor:lua([[return vim.tbl_map(function(tab) return tab.title end, require('querent.buffers').current_session().tabs)]])
      end
      for turn, line in ipairs({ 1, 2, 1, 1 }) do
        editor:keys(line .. 'G<CR>')
        -- Each run makes a new tab, also when it takes the place of another one.
        editor:until_true(
          [[
            local current = require('querent.buffers').current_session().current
            _G.before = _G.before or {}
            if current and not vim.list_contains(_G.before, current.number) then
              table.insert(_G.before, current.number)
            end
            return #_G.before == ...
          ]],
          turn
        )
        titles()
      end
      equal(titles(), { 'select 1 as one', 'select 2 as two' })
      editor:keys('<C-w>j')
      editor:keys('gp')
      editor:sees('• select 1')
      editor:keys('<C-w>k')
      editor:keys('1G<CR>')
      editor:sees('3 select 1 as one')
      equal(titles(), { 'select 1 as one', 'select 2 as two', 'select 1 as one' })
    end,
  },
  {
    'a cut value says so when it is copied',
    function()
      local editor = rows_of('select repeat(\'x\', 1000001) as wide, 1 as one;\n')
      editor:keys('yc')
      editor:sees('the first 1,000,000 characters copied')
      editor:command('Querent copy csv')
      editor:sees('1 value was longer than 1,000,000 characters and lost the end')
    end,
  },
  {
    'words of the database have a margin',
    function()
      local editor = world.with('shop', 'do $$ begin raise notice E\'hi\\n The transaction has failed.\'; end $$;\n')
      editor:keys('<CR>')
      editor:sees(' │ NOTICE: hi')
      editor:sees(' │  The transaction has failed.')
    end,
  },
  {
    'a selection is copied as rows or as text of one value',
    function()
      local editor = rows_of('select id, name from customers order by id;\n')
      local function copied(keys, wanted)
        editor:lua('_G.copied = nil')
        editor:keys(keys)
        editor:until_true('return _G.copied ~= nil')
        equal(editor:lua('return _G.copied'), wanted, keys)
      end
      copied('ggVjy', '1,Ada\n2,Grace\n')
      copied('gg<Tab>vly', 'Ad')
      copied('ggvjy', '1,Ada\n2,Grace\n')
    end,
  },
  {
    'only rows of one table can be copied as insert',
    function()
      local editor = world.with('shop', 'select a.id, b.name from customers a join customers b on a.id = b.id + 1;\nselect id from customers;\n')
      editor:keys('<CR>')
      editor:sees('2 rows')
      editor:keys('<C-w>j')
      editor:keys('Y')
      editor:sees('All 2 rows as JSON')
      equal(editor:screen():find('insert statements', 1, true), nil)
      editor:keys('<Esc>')
      editor:sees_no('All 2 rows as JSON')
      editor:command('Querent copy insert')
      editor:sees('don\'t come from one table')
      editor:keys('<C-w>k')
      editor:keys('2G<CR>')
      editor:sees('3 rows')
      editor:keys('<C-w>j')
      editor:keys('Y')
      editor:sees('All 3 rows as insert statements')
    end,
  },
  {
    'a jump finds its row also while the rows arrive and more rows keep the place',
    function()
      local editor = rows_of('select g from generate_series(1, 500000) g;\n')
      editor:keys('4000G')
      editor:sees('row 4,000 ')
      editor:keys('M')
      editor:sees('500,000 rows · ')
      editor:sees('row 4,000 ')
      editor:until_true([[return require('querent.buffers').current_session().current.lines == 500000]])
      editor:lua([[
        local results = require('querent.results')
        local tab = require('querent.buffers').current_session().current
        -- As if only the first rows were here yet.
        tab.lines = 1000
        results.go_to_row(tab, 450000)
        _G.early = { vim.api.nvim_win_get_cursor(0)[1], tab.wanted.row }
        tab.lines = 500000
        results.go_to_row(tab, tab.wanted.row)
      ]])
      equal(editor:lua('return _G.early'), { 1002, 450000 })
      editor:sees('row 450,000 ')
      editor:keys('/499999<CR>')
      editor:sees('finds only rows that you have seen')
    end,
  },
  {
    'a result of another file does not come over the one that is on the screen',
    function()
      local editor = world.with('shop', 'select pg_sleep(1), 1 as late;\n')
      editor:keys('<CR>')
      editor:sees('running')
      editor:command('edit ' .. world.file('quick.sql', 'select 2 as quick;\n'))
      editor:command('Querent connect live')
      editor:sees('quick.sql !live')
      editor:keys('<CR>')
      editor:sees(' quick')
      editor:sees('1 row · ')
      vim.wait(1100)
      equal(editor:result().connection, 'live')
      equal(editor:screen():find(' late ', 1, true), nil)
      editor:command('Querent previous')
      editor:sees(' late')
    end,
  },
  {
    'without rows, G and gg go to the lines of the text',
    function()
      local editor = world.with('shop', 'select * from nowhere;\n')
      editor:keys('<CR>')
      editor:sees('Code: 42P01')
      editor:is_done()
      editor:goes_to_results()
      editor:type('G')
      editor:until_true('return vim.fn.line(".") == vim.fn.line("$") and vim.fn.line("$") > 3')
      for keys, line in pairs({ gg = 1, ['3G'] = 3, ['2gg'] = 2 }) do
        editor:type(keys)
        editor:until_true('return vim.fn.line(".") == ...', line)
      end
    end,
  },
  {
    'keys that change text in a file name the right ones and close nothing',
    function()
      local editor = rows_of('select 1 as one;\n')
      for _, key in ipairs({ 'x', 'D', 'R', 'O' }) do
        editor:keys(key)
        editor:sees('i changes a value')
        editor:sees(' one ')
        editor:lua([[require('querent.util').clear_message()]])
        editor:sees_no('i changes a value')
      end
    end,
  },
  {
    'a write on a read-only connection names the setting',
    function()
      local editor = world.with('reports', 'update customers set name = name where id = 1;\n')
      editor:keys('<CR>')
      editor:sees('`reports` is set to read-only')
    end,
  },
}
