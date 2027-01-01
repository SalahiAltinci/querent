--- One row from top to bottom: what the window shows, and that it does what the table does.
local world = require('world')
local equal = world.equal

--- A Neovim with a row of a statement in the window.
local function row_of(sql, options)
  options = options or {}
  local editor = world.with(options.connection or 'shop', sql .. ';\n', options)
  editor:keys('<CR>')
  editor:sees('row 1 ')
  editor:is_done()
  editor:keys('<C-w>j')
  if not options.is_fixed then
    editor:sees('i change')
  end
  editor:keys('K')
  editor:sees('╭ ')
  return editor
end

local function sql(statement)
  return (world.querent('run', 'shop', statement):gsub('^[^\n]*\n', ''):gsub('\n+$', ''))
end

local function people()
  sql('drop table if exists r cascade')
  sql('create table r (id int primary key, name text not null, note text, amount numeric(8,2) check (amount > 0))')
  sql("insert into r values (1, 'Ada', 'a', 1), (2, 'Eva', null, 2.5), (3, 'Bo', '', 3)")
end

local PEOPLE = 'select * from r order by id'

--- Has Neovim stand still for a while, so that all keys that come now wait for each other.
local function is_busy(editor)
  editor:lua([[vim.schedule(function() vim.uv.sleep(400) end)]])
end

--- Which value the cursor is on, in the table and in this window.
local function places(editor)
  return editor:lua([[
    local tab = require('querent.buffers').current_session().current
    local place = require('querent.results').place()
    return { place.row, place.column, vim.fn.line('.'), vim.api.nvim_win_get_cursor(vim.fn.bufwinid(tab.buffer))[1] }
  ]])
end

return {
  {
    'a row has a line for each column with its value, type and keys',
    function()
      local editor = row_of('select * from orders order by id', { height = 34 })
      editor:sees('╭ Row 1 of 120 · orders')
      editor:sees('│ id          │ 1 ')
      editor:sees('integer key')
      editor:sees('integer → customers.id')
      editor:sees('numeric(10,2)')
      editor:sees('│ detail      │ {"a": [1, 2.50], "b": null}')
      equal(editor:screen():find('gd goes there', 1, true), nil)
      editor:type('j')
      editor:sees('gd goes there')
      editor:type('j')
      editor:sees_no('gd goes there')
      people()
      editor = row_of(PEOPLE .. ' desc')
      editor:keys('J')
      editor:sees('╭ Row 2 of 3')
      editor:sees('│ note   │ <null>')
      editor:sees('│ name   │ Eva')
      -- A key of two columns leads to a row, and to no single column. Another schema has its name.
      sql('create schema far')
      sql('create table far.offices (country text, city text, primary key (country, city))')
      sql('create table visits (id int references orders, country text, town text, foreign key (country, town) references far.offices)')
      sql('insert into visits values (1, null, null)')
      editor = row_of('select * from visits', { is_fixed = true })
      editor:sees('integer → orders.id')
      editor:sees('│ country │ <null>')
      editor:sees('text → far.offices ')
      sql('drop table visits')
      sql('drop schema far cascade')
    end,
  },
  {
    'J and K go through the rows and the table goes along',
    function()
      people()
      local editor = row_of(PEOPLE)
      editor:type('jJ')
      editor:sees('╭ Row 2 of 3')
      editor:sees('│ name   │ Eva')
      equal(places(editor), { 2, 2, 2, 4 })
      editor:type('5J')
      editor:sees('╭ Row 3 of 3')
      editor:keys('J')
      editor:sees('this is the last row')
      editor:type('2K')
      editor:sees('╭ Row 1 of 3')
      editor:sees_no('this is the last row')
      editor:keys('K')
      editor:sees('this is the first row')
      equal(places(editor), { 1, 2, 2, 3 }, 'the column stays')
      editor:keys('q')
      editor:sees_no('╭ Row')
      equal(editor:lua([[return vim.bo.filetype]]), 'querent-results')
      equal(editor:lua([[return require('querent.results').place().column]]), 2)
      editor:type('jK')
      editor:sees('╭ Row 2 of 3')
      editor:keys('<Esc>')
      editor:sees_no('╭ Row')
    end,
  },
  {
    'a column is found by a part of its name in a row with two hundred',
    function()
      local columns = {}
      for index = 1, 200 do
        columns[index] = ("%d as %s_%d"):format(index, index == 150 and 'a_name_that_is_longer_than_the_room_on_a_small_screen' or 'column', index)
      end
      local editor = row_of('select ' .. table.concat(columns, ', '), { is_fixed = true, width = 80, height = 24 })
      editor:sees('│ column_1 ')
      editor:type('/small_screen_150<CR>')
      editor:sees('│ 150 ')
      equal(places(editor), { 1, 150, 150, 3 })
      editor:keys('G')
      editor:sees('│ column_200 ')
      editor:sees('│ 200 ')
      editor:type('/199<Esc>')
      editor:sees_no('╭ Columns')
      equal(places(editor), { 1, 200, 200, 3 }, 'Esc leaves the cursor where it was')
      for _, line in ipairs(editor:lines()) do
        assert(vim.api.nvim_strwidth(line) <= 80, line)
      end
    end,
  },
  {
    'what is typed behind a search is for the column that it finds',
    function()
      people()
      local editor = row_of(PEOPLE, { height = 34 })
      editor:sees('i change')
      is_busy(editor)
      editor:keys('/note<CR>sone<CR>')
      editor:sees('│ note   │*one')
      editor:sees('│ id     │ 1 ')
      for _, its in ipairs({
        { '/amo<CR>gg/name<CR>stwo<CR>', '│ name   │*two' },
        { 'gg/note<CR><Tab>s4<CR>', '│ amount │*4' },
        { 'gg/amount<CR>Js5<CR>', '│ amount │*5' },
      }) do
        editor:is_done()
        is_busy(editor)
        editor:keys(its[1])
        editor:sees(its[2])
      end
      editor:sees('╭ Row 2 of 3')
      editor:type('K')
      editor:sees('╭ Row 1 of 3')
      editor:sees('│ id     │ 1 ')
      editor:sees('2 changed')
    end,
  },
  {
    'n and N go on to the other columns that were found',
    function()
      people()
      local editor = row_of(PEOPLE)
      editor:type('n')
      editor:sees('/ finds a column first')
      -- `amount`, which begins with it, and `name`.
      editor:type('/am<CR>')
      editor:sees_no('╭ Columns')
      equal(places(editor)[2], 4)
      editor:type('n')
      editor:until_true([[return require('querent.results').place().column == 2]])
      editor:type('n')
      editor:until_true([[return require('querent.results').place().column == 4]])
      editor:type('N')
      editor:until_true([[return require('querent.results').place().column == 2]])
      editor:type('/note<CR>n')
      editor:sees('this is the only column that was found')
      equal(places(editor)[2], 3)
    end,
  },
  {
    'Enter shows a long value whole and yc copies it',
    function()
      local editor = row_of("select 1 as id, repeat('long ', 300) || 'end' as text", { is_fixed = true, width = 80, height = 24 })
      editor:sees('long…')
      editor:keys('j<CR>')
      editor:sees('q closes, y copies')
      editor:keys('$')
      editor:sees('long end')
      editor:keys('q')
      editor:sees_no('long end')
      editor:sees('╭ Row 1 of 1')
      editor:type('yc')
      editor:sees('copied')
      equal(editor:lua([[return vim.fn.getreg('"')]]), ('long '):rep(300) .. 'end')
      equal(places(editor), { 1, 2, 2, 3 })
    end,
  },
  {
    'what is selected in the window is copied for other programs too',
    function()
      local editor = row_of("select 1 as id, 'one two' as text", { is_fixed = true })
      for _, its in ipairs({ { 'jvey', 'one' }, { 'VY', ' text │ one two' } }) do
        editor:type(its[1])
        editor:sees('the selected text copied')
        equal(editor:lua([[return { vim.fn.getreg('+'), vim.fn.getreg('"') }]]), { its[2], its[2] })
        editor:lua([[require('querent.util').clear_message()]])
      end
      editor:sees('╭ Row 1 of 1')
    end,
  },
  {
    'values are changed and saved with the keys of the table',
    function()
      people()
      local editor = row_of(PEOPLE, { width = 120, height = 34 })
      -- Typed at once, as somebody does who knows the keys.
      editor:type('jAline<CR>jgn')
      editor:sees('│ name   │*Adaline')
      editor:sees('│ note   │*<null>')
      editor:sees('~  1 │*Adaline │*<null>')
      editor:sees('Ctrl-S saves')
      editor:type('ksAda L<Tab>')
      editor:sees('│ name   │*Ada L')
      -- The next one is below, and not in the next row.
      editor:type('<C-u>first<Esc>')
      editor:sees('Up Down too')
      editor:type('<Down>')
      editor:sees('│ note   │*first')
      equal(places(editor), { 1, 4, 4, 3 })
      editor:type('J')
      editor:sees('╭ Row 2 of 3')
      editor:type('dd')
      editor:sees('╭ Row 2 of 3, deleted')
      editor:type('<C-s>')
      editor:sees('Save on shop')
      editor:sees("update public.r set name = 'Ada L', note = 'first' where id = 1")
      editor:sees('delete from public.r where id = 2')
      editor:answers('y')
      editor:sees('2 rows saved')
      editor:sees('╭ Row 2 of 2')
      editor:sees('│ name   │ Bo')
      equal(sql(PEOPLE), '1\tAda L\tfirst\t1.00\n3\tBo\t\t3.00')
      editor:type(':w<CR>')
      editor:sees('there is nothing to save')
    end,
  },
  {
    'a new row is filled from top to bottom',
    function()
      people()
      local editor = row_of(PEOPLE)
      editor:type('o')
      editor:sees('╭ New row')
      editor:sees('│ name   │ <needed>')
      editor:type('7<Tab>Kim<Tab><Tab>4.5<CR>')
      editor:sees('│ name   │ Kim')
      editor:sees('│ note   │ <null>')
      editor:sees('│ amount │ 4.5')
      editor:type('<C-s>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      editor:sees('╭ Row 4 of 4')
      equal(sql('select * from r where id = 7'), '7\tKim\t\\N\t4.50')
    end,
  },
  {
    'why a row was not saved is said below what was changed',
    function()
      people()
      local editor = row_of(PEOPLE, { width = 90, height = 34 })
      editor:type('jjjs-1<CR><C-s>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('! the database refuses this')
      local lines = editor:lines()
      local at = vim.iter(ipairs(lines)):find(function(_, line)
        return line:find('│ amount │*-1', 1, true)
      end)
      assert(at and lines[at + 1]:find('! the database refuses this', 1, true), editor:screen())
      editor:type('u')
      editor:sees_no('the database refuses this')
      equal(sql(PEOPLE), '1\tAda\ta\t1.00\n2\tEva\t\\N\t2.50\n3\tBo\t\t3.00')
    end,
  },
  {
    'why a row was not deleted is said at the row, and goes with the mark',
    function()
      people()
      sql('create table about (id int primary key, r int references r)')
      sql('insert into about values (1, 1)')
      local editor = row_of(PEOPLE, { width = 90, height = 34 })
      editor:sees('i change')
      editor:type('jjsnew<CR>dd')
      editor:sees('╭ Row 1 of 3, deleted')
      editor:type('<C-s>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('! the database refuses this')
      local lines = editor:lines()
      local at = vim.iter(ipairs(lines)):find(function(_, line)
        return line:find('│ id     │', 1, true)
      end)
      assert(at and lines[at + 1]:find('! the database refuses this', 1, true), editor:screen())
      editor:type('dd')
      editor:sees_no('the database refuses this')
      editor:sees('│ note   │*new')
      sql('drop table about')
    end,
  },
  {
    'closing or leaving the window after a change leads to the rows, in every way',
    function()
      people()
      local editor = row_of(PEOPLE, { height = 34 })
      editor:sees('i change')
      local text = editor:lua([[return vim.api.nvim_buf_get_lines(vim.fn.bufnr('sql'), 0, -1, false)]])
      for index, way in ipairs({ ':q<CR>', 'ZZ', '<C-w>c', '<C-w>q', ':close<CR>', '<C-w>j', '<C-w>k', '<C-w>p', 'q', '<Esc>' }) do
        -- Each opens a window over this one.
        editor:type(({ ('/note<CR>s%d<CR>'):format(index), 'g?q', '/<Esc>', '<CR>q' })[index % 4 + 1])
        editor:sees_no('╭ Columns')
        editor:sees('╭ Row 1 of 3')
        editor:is_done()
        editor:type(way)
        editor:sees_no('╭ Row')
        equal(editor:lua('return vim.bo.filetype'), 'querent-results', way)
        editor:type('K')
        editor:sees('╭ Row 1 of 3')
      end
      equal(editor:lua([[return vim.api.nvim_buf_get_lines(vim.fn.bufnr('sql'), 0, -1, false)]]), text)
    end,
  },
  {
    'the window goes when another window or another result comes',
    function()
      people()
      local editor = row_of(PEOPLE)
      editor:type('<C-w>k')
      editor:sees_no('╭ Row')
      editor:sees('1,1')
      editor:type('<C-w>jK')
      editor:sees('╭ Row 1 of 3')
      -- The same statement again keeps it, with the new values.
      sql("update r set name = 'Ann' where id = 1")
      editor:lua([[
        local session = require('querent.buffers').current_session()
        require('querent.async').go(require('querent.run').run, session, { text = session.current.sql })
      ]])
      editor:sees('│ name   │ Ann')
      editor:sees('╭ Row 1 of 3')
      editor:is_done()
      editor:lua([[
        local session = require('querent.buffers').current_session()
        require('querent.async').go(require('querent.run').run, session, { text = 'select 1 as other' })
      ]])
      editor:sees('1 row ')
      editor:sees_no('╭ Row')
    end,
  },
  {
    'a production connection is named in the border',
    function()
      local editor = row_of('select 1 as one', { connection = 'live', is_fixed = true })
      editor:sees('╭ PRODUCTION live ')
      editor:sees('Row 1 of 1')
    end,
  },
  {
    'the hint in the first line opens the row, and a click goes to a value',
    function()
      people()
      local editor = world.with('shop', PEOPLE .. ';\n', { width = 120 })
      editor:keys('<CR>')
      editor:sees('Eva')
      editor:click('Eva')
      editor:sees('K whole row')
      editor:click('K whole row')
      editor:sees('╭ Row 2 of 3')
      editor:click('2.50  ')
      editor:until_true('return vim.fn.line(".") == 4')
      equal(places(editor), { 2, 4, 4, 4 })
      editor:type('K')
      editor:sees('╭ Row 1 of 3')
      editor:type('g?')
      editor:sees('Find a column by a part of its name')
      editor:type('q')
      editor:sees_no('Find a column by a part of its name')
      editor:sees('╭ Row 1 of 3')
    end,
  },
}
