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
      editor:keys('gg')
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
      editor:keys('p')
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
      editor:keys('x')
      editor:sees_no('• select 1')
    end,
  },
  {
    'a closed tab is released in the engine',
    function()
      local editor = rows_of('select 1;\n')
      local id = editor:lua([[return require('querent.buffers').current_session().tabs[1].id]])
      editor:keys('x')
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
}
