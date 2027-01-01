--- The key that repeats the last change of a row somewhere else.
local world = require('world')
local equal = world.equal

local PEOPLE = 'select * from people order by id'

local function rows_of(sql, options)
  local editor = world.with('shop', sql .. ';\n', options)
  editor:keys('<CR>')
  editor:sees('row 1 ')
  editor:is_done()
  editor:keys('<C-w>j')
  editor:sees('i change')
  return editor
end

local function people()
  world.querent('run', 'shop', 'drop table if exists people')
  world.querent('run', 'shop', 'create table people (id int primary key, name text, note text)')
  world.querent('run', 'shop', "insert into people values (1, 'Ada', 'a'), (2, 'Eva', null), (3, 'Bo', ''), (4, 'Cy', 'd'), (5, 'Di', 'e')")
end

local function rows()
  return (world.querent('run', 'shop', PEOPLE):gsub('^[^\n]*\n', ''):gsub('\n+$', ''))
end

local function save(editor)
  editor:type('<C-s>')
  editor:sees('Save on shop')
  editor:answers('y')
  editor:sees('rows saved')
end

return {
  {
    'a value that is there already is no change, and leaves nothing to undo',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:type('<Tab>sZoe<CR>')
      editor:sees('1 changed')
      editor:type('.')
      editor:sees('this is the value already')
      editor:type('u')
      editor:sees_no('1 changed')
      editor:sees('   1 │ Ada')
      -- It doesn't take away what can be done again either.
      editor:type('sAda<CR>')
      editor:sees('this is the value already')
      editor:type('<C-r>')
      editor:sees('1 changed')
      editor:sees('│*Zoe')
    end,
  },
  {
    'a dot repeats a value, a null and a deleted row where the cursor is',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:type('.')
      editor:sees('there is no change yet to repeat')
      editor:type('<Tab>sZoe<CR>j.')
      editor:sees('2 changed')
      editor:sees('~  2 │*Zoe')
      -- Also in another column, as in Vim.
      editor:type('<Tab>j.')
      editor:sees('│ Bo   │*Zoe')
      editor:type('kgnk.')
      editor:sees('~  1 │*Zoe  │*<null>')
      editor:type('GddK')
      editor:sees('1 deleted')
      editor:sees('╭ Row 5 of 5')
      editor:type('K.')
      editor:sees('2 deleted')
      editor:type('.')
      editor:sees('this row is marked as deleted already')
      editor:type('q')
      editor:sees('2 deleted')
      save(editor)
      equal(rows(), '1\tZoe\t\\N\n2\tZoe\t\\N\n3\tBo\tZoe')
    end,
  },
  {
    'with a number or a selection a dot changes more rows, and after u it changes one again',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:type('<Tab><Tab>sx<CR>j3.')
      editor:sees('4 changed')
      editor:type('u')
      editor:sees('1 changed')
      editor:type('.')
      editor:sees('2 changed')
      editor:type('jVj.')
      editor:sees('4 changed')
      editor:type('<Esc>u')
      editor:sees('2 changed')
      -- As many rows as the last time.
      editor:type('3G2dd')
      editor:sees('2 deleted')
      editor:type('uu')
      editor:sees('1 changed')
      editor:type('gg.')
      editor:sees('2 deleted')
      save(editor)
      equal(rows(), '3\tBo\t\n4\tCy\td\n5\tDi\te')
    end,
  },
  {
    'a dot works in another result, and not for texts that each row has for itself',
    function()
      people()
      local editor = rows_of(PEOPLE .. ';\nselect * from customers order by id')
      editor:type('<Tab>sZoe<CR>')
      editor:sees('1 changed')
      editor:type('<C-w>kj<CR>')
      editor:sees('Grace')
      editor:type('<C-w>j')
      editor:sees('i change')
      editor:type('<Tab>.')
      editor:sees('1 changed')
      editor:sees('~  1 │*Zoe')
      -- A refused value is no change.
      editor:type('0s<C-u><CR>')
      editor:sees('an empty text is no number')
      editor:type('<Tab>j.')
      editor:sees('2 changed')
      editor:lua([[vim.fn.setreg('0', 'a\nb'); vim.fn.setreg('"', 'a\nb')]])
      editor:type('Vjp')
      editor:sees('2 rows got one line each')
      editor:type('<Esc>.')
      editor:sees('the last change gave each row a text of its own')
      editor:type('ZQ')
    end,
  },
}
