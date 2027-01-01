--- Changing the rows of a result: what the screen shows, and that nothing gets lost before it is saved.
local world = require('world')
local equal = world.equal

--- A Neovim with the cursor in the result of a statement, once it is known what can be changed.
local function rows_of(sql, options)
  options = options or {}
  local editor = world.with(options.connection or 'shop', sql .. ';\n', options)
  editor:keys('<CR>')
  editor:sees('row 1 ')
  editor:keys('<C-w>j')
  if not options.is_fixed then
    editor:sees('i change')
  end
  return editor
end

--- A table `p` with four rows, for tests that change it.
local function people()
  world.querent('run', 'shop', 'drop table if exists p')
  world.querent('run', 'shop', 'create table p (id int primary key, name text, note text)')
  world.querent('run', 'shop', "insert into p values (1, 'Ada', 'a'), (2, 'Eva', null), (3, 'Bo', ''), (4, 'Cy', 'd')")
end

local function rows()
  return world.querent('run', 'shop', 'select * from p order by id'):gsub('^[^\n]*\n', ''):gsub('\n+$', '')
end

local function sql(statement)
  return (world.querent('run', 'shop', statement):gsub('^[^\n]*\n', ''):gsub('\n+$', ''))
end

--- What the user has made of a value.
local function value_of(editor, row, column)
  return editor:lua(
    [[
      local tab = require('querent.buffers').current_session().current
      return require('querent.edit').value(tab, ...)
    ]],
    row,
    column
  )
end

local function changes(editor)
  return editor:lua([[return require('querent.buffers').current_session().current.unsaved]])
end

local BEFORE = '1\tAda\ta\n2\tEva\t\\N\n3\tBo\t\n4\tCy\td'
local PEOPLE = 'select * from p order by id'

return {
  {
    'changed and new and deleted rows have marks and one save writes them all',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>Aline<CR>')
      editor:sees('~  1 │*Adaline │ a')
      editor:sees('1 changed, not saved')
      editor:keys('j<Tab>ix<CR>')
      editor:sees('~  2 │ Eva     │*x')
      editor:keys('jgn')
      editor:sees('~  3 │ Bo      │*<null>')
      editor:keys('jdd')
      editor:sees('×  4 │ Cy')
      -- Typed at once, as somebody does who knows the keys.
      editor:keys('o9<Tab>dd<Tab>new<CR>')
      editor:sees('+        9 │ dd')
      editor:sees('3 changed, 1 new, 1 deleted, not saved')
      editor:sees('p order by id ~ ×')
      equal(rows(), BEFORE, 'nothing is saved yet')
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:sees("update public.p set name = 'Adaline' where id = 1 and name = 'Ada'")
      editor:sees('5 rows of p on shop')
      editor:answers('y')
      editor:sees('5 rows saved')
      equal(rows(), '1\tAdaline\ta\n2\tEva\tx\n3\tBo\t\\N\n9\tdd\tnew')
      editor:sees('  9 │ dd      │ new')
      editor:sees_no('not saved')
      -- What was saved isn't undone by accident.
      editor:keys('u')
      editor:sees('nothing to undo')
      equal(rows(), '1\tAdaline\ta\n2\tEva\tx\n3\tBo\t\\N\n9\tdd\tnew')
    end,
  },
  {
    'undo and redo go through every step',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      -- The hints can be clicked.
      editor:click('undoes')
      editor:sees_no('not saved')
      editor:keys('<C-r>')
      editor:sees('*AdaX')
      editor:keys('jVjd')
      editor:sees('1 changed, 2 deleted')
      editor:keys('yp')
      editor:sees('1 changed, 1 new, 2 deleted')
      editor:keys('u')
      editor:sees('1 changed, 2 deleted, not saved')
      editor:keys('u')
      editor:sees('rows · 1 changed, not saved')
      editor:keys('u')
      editor:sees_no('not saved')
      editor:sees('  1 │ Ada  │')
      editor:keys('3<C-r>')
      editor:keys('<C-r><C-r>')
      editor:sees('1 changed, 1 new, 2 deleted')
      -- The same value again is no change.
      editor:keys('uugg0<Tab>A<BS><CR>')
      editor:sees_no('not saved')
      equal(rows(), BEFORE)
    end,
  },
  {
    'a deleted mark goes away with the same key and a new row just goes',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('dd')
      editor:sees('1 deleted')
      -- What somebody types on after a key that could not begin a text is no other key.
      editor:keys('idd')
      editor:sees('marked as deleted')
      editor:answers('dd')
      editor:sees_no('1 deleted')
      editor:answers('o')
      editor:sees('<needed>')
      editor:keys('<C-c>dd')
      editor:sees_no('<needed>')
      editor:keys('gg3dd')
      editor:sees('3 deleted')
    end,
  },
  {
    'values with several lines and strange characters come back exactly',
    function()
      people()
      local value = 'it\'s "x" \\ \r\n\tü😀 │ $1 :id ?\n\n'
      local editor = rows_of(PEOPLE)
      editor:lua([[vim.fn.setreg('a', ...)]], value)
      -- `Enter` takes a value in one line, wherever it stands. `Ctrl-J` makes a line.
      editor:keys('<Tab><CR>')
      editor:sees('i changes it')
      editor:keys('A<C-j>!<Esc>')
      editor:sees('Ctrl-C leaves it as it was')
      editor:keys('<CR>')
      editor:sees('*Ada↵!')
      editor:keys('u')
      editor:sees_no('not saved')
      editor:lua([[
        require('querent.edit').change({ large = true })
        vim.api.nvim_buf_set_lines(0, 0, -1, false, vim.split(..., '\n', { plain = true }))
      ]], value)
      editor:keys('<Esc><CR>')
      editor:sees('1 changed, not saved')
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(world.querent('run', 'shop', 'select encode(convert_to(name, \'UTF8\'), \'hex\') from p where id = 1'):match('\n(%x+)'), (value:gsub('.', function(char)
        return ('%02x'):format(char:byte())
      end)))
    end,
  },
  {
    'a short value is changed in its place, also after Enter, and a long one in a larger window',
    function()
      people()
      sql("update p set note = repeat('long ', 40) where id = 2")
      local editor = rows_of(PEOPLE)
      local function is_large()
        return editor:lua('return vim.api.nvim_win_get_config(0).border ~= "none" and vim.api.nvim_win_get_height(0) > 1')
      end
      editor:type('<Tab><CR>')
      editor:sees('i changes it')
      editor:type('i')
      editor:sees('Enter or Esc Esc takes it')
      equal(is_large(), false)
      editor:type('X<CR>')
      editor:sees('*XAda')
      editor:type('j<Tab><CR>')
      editor:sees('i changes it')
      editor:type('i')
      editor:sees('Ctrl-J new line')
      equal(is_large(), true)
      editor:type('<C-c>ZQ')
    end,
  },
  {
    'the window of a value can change it and json keeps its meaning',
    function()
      local editor = rows_of('select id, detail from orders where id = 5')
      editor:keys('<Tab><CR>')
      editor:sees('i changes it')
      editor:keys('i')
      editor:sees('Ctrl-C leaves it as it was')
      -- Only looking at it changes nothing, although it is shown with other spaces.
      editor:keys('<Esc><CR>')
      editor:sees_no('Ctrl-C leaves it')
      equal(editor:screen():find('not saved', 1, true), nil)
      editor:keys('i')
      editor:sees('Ctrl-C leaves it as it was')
      editor:keys('<Esc>:%s/2.50/7.250/<CR><CR>')
      editor:sees('1 changed, not saved')
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('{"a": [1, 7.250], "b": null}')
      editor:sees('1 row saved')
    end,
  },
  {
    'null and an empty text and the word null stay three things',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('j<Tab><Tab>inull<CR>')
      editor:sees('this is the word `null`')
      editor:sees('~  2 │ Eva  │*null')
      -- Opening a null and leaving it again changes nothing.
      editor:keys('ui<Esc><Esc>')
      editor:sees_no('not saved')
      -- An empty text in place of the null.
      editor:keys('ix<BS><CR>')
      editor:sees('1 changed')
      editor:keys('<S-Tab><S-Tab>A<C-u><CR>')
      editor:sees('an empty text is no number')
      editor:keys(':w<CR>')
      editor:sees("set note = '' where id = 2 and note is null")
      editor:answers('y')
      editor:sees('1 row saved')
      equal(rows(), (BEFORE:gsub('Eva\t\\N', 'Eva\t')))
    end,
  },
  {
    'what can not be changed says why at the first key',
    function()
      world.querent('run', 'shop', 'create table no_key (a int)')
      world.querent('run', 'shop', 'insert into no_key values (1)')
      for _, case in ipairs({
        { 'select * from cheap', '`cheap` is a view' },
        { 'select * from no_key', '`no_key` has no primary key' },
        { 'select name from customers', 'add `id` to the statement' },
        { 'select upper(name) as name, id from customers', 'the statement computes this value' },
        { 'select a.id, b.name from customers a join customers b on true', 'uses `customers` more than once' },
        { 'select id from customers union select id from orders', 'puts the rows of several queries' },
        { 'select * from customers', '`reports` is set to read-only', connection = 'reports' },
      }) do
        local editor = rows_of(case[1], { is_fixed = true, connection = case.connection })
        editor:keys('i')
        editor:sees(case[2])
        editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
        world.close_all()
      end
    end,
  },
  {
    'somebody who is faster than the answer of the engine changes nothing that can not be changed',
    function()
      local editor = rows_of('select name from customers', { is_fixed = true })
      editor:until_true([[return require('querent.buffers').current_session().current.origin ~= nil]])
      editor:lua([[
        local tab = require('querent.buffers').current_session().current
        local client = require('querent.client')
        local request = client.request
        client.request = function(method, ...)
          if method == 'querent/origin' then require('querent.async').sleep(700) end
          return request(method, ...)
        end
        tab.origin = nil
      ]])
      editor:keys('iquick<CR>')
      editor:sees('add `id` to the statement')
      editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
      equal(editor:lua([[return require('querent.buffers').current_session().current.unsaved]]), 0)
      equal(editor:screen():find('quick', 1, true), nil)
    end,
  },
  {
    'in a join the columns of one table can be changed',
    function()
      local editor = rows_of(
        'select c.name, o.id, o.price, o.price * 2 as double from orders o join customers c on c.id = o.customer_id where o.id < 4 order by o.id'
      )
      editor:keys('i')
      editor:sees('only values of `orders`')
      editor:answers('dd')
      editor:sees('not add or delete rows')
      editor:keys('<Tab><Tab>A<C-u>8<CR>')
      editor:sees('*8')
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      -- The statement runs again for what it computes.
      editor:sees('16.00')
      editor:sees('row 1 · price')
    end,
  },
  {
    'nothing that was typed goes without a question',
    function()
      people()
      world.querent('run', 'shop', 'drop table if exists many')
      world.querent('run', 'shop', 'create table many as select g as id, null::text as name from generate_series(1, 9000) g')
      world.querent('run', 'shop', 'alter table many add primary key (id)')
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>')
      editor:sees('1 changed')
      local function asks(title, keys)
        editor:keys(keys)
        editor:sees(title)
        editor:sees('Throw them away')
        editor:answers('<CR>')
        editor:sees_no('Throw them away')
        editor:sees('*AdaX')
      end
      asks('Close this result', 'gX')
      asks('Close this result', ':Querent close<CR>')
      asks('Leave Neovim', ':qa<CR>')
      asks('Run it again', '<C-w>k<CR>')
      asks('Use live here', ':Querent connect live<CR>')
      asks('Close sql', ':Querent close<CR>')
      asks('Disconnect', ':Querent disconnect<CR>')
      equal(editor:lua([[return vim.b.querent]]), 'shop')
      -- Other tabs come and go.
      editor:keys('oselect 1 as one;<Esc><CR>')
      editor:sees(' one ')
      editor:sees('1 row not saved')
      editor:keys('<C-w>jH')
      editor:sees('*AdaX')
      -- Hidden, and back.
      editor:keys('q')
      editor:sees('1 row not saved')
      editor:command('Querent results')
      editor:sees('*AdaX')
      -- Throwing them away is possible too.
      editor:keys('gg<CR>')
      editor:sees('Run it again')
      editor:answers('d')
      editor:sees_no('*AdaX')
      equal(rows(), BEFORE)
      world.close_all()

      editor = rows_of('select * from many order by id')
      editor:keys('<Tab>iX<CR>M')
      editor:sees('Get more rows')
      editor:answers('s')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('9,000 rows')
      editor:sees('1 │ X')
    end,
  },
  {
    'a file that is closed by force keeps the changes until it is open again',
    function()
      people()
      local editor, name = rows_of(PEOPLE)
      name = editor:lua([[return vim.api.nvim_buf_get_name(require('querent.buffers').tabs()[1])]])
      editor:keys('<Tab>AX<CR><C-w>k')
      editor:command('bdelete')
      editor:sees('still has rows with changes')
      editor:command('edit ' .. name)
      editor:until_true([[return vim.b.querent == 'shop']])
      editor:command('Querent results')
      editor:sees('*AdaX')
      editor:keys('<C-w>j:w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(rows(), (BEFORE:gsub('Ada', 'AdaX')))
    end,
  },
  {
    'leaving saves or throws away and then neovim ends',
    function()
      for _, case in ipairs({ { 's', 'AdaX', 'qa' }, { 'd', 'Ada', 'qa' }, { 's', 'AdaX', 'wqa' } }) do
        people()
        local editor = rows_of(PEOPLE)
        editor:keys('<Tab>AX<CR>')
        editor:command(case[3])
        editor:sees('Leave Neovim')
        editor:answers(case[1])
        if case[1] == 's' then
          editor:sees('Save on shop')
          editor:answers('y')
        end
        assert(editor:has_ended())
        equal(rows(), (BEFORE:gsub('Ada', case[2])))
      end
    end,
  },
  {
    'an empty table gets its first row',
    function()
      people()
      world.querent('run', 'shop', 'delete from p')
      local editor = world.with('shop', PEOPLE .. ';\n')
      editor:keys('<CR>')
      editor:sees('No rows.')
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('o')
      editor:sees('<needed>')
      editor:keys('<C-c>:w<CR>')
      editor:sees('! `id` needs a value')
      editor:keys('i1<CR>:w<CR>')
      editor:sees('insert into public.p (id) values (1)')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(rows(), '1\t\\N\t\\N')
    end,
  },
  {
    'copying says that the changes are not in the copy',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      editor:keys('yy')
      editor:sees('without the changes that aren\'t saved')
      equal(editor:lua('return _G.copied'), '1,Ada,a\n')
      editor:keys('yc')
      editor:sees('the value copied')
      equal(editor:lua('return _G.copied'), 'AdaX')
      editor:keys('o<C-c>yy')
      editor:sees('isn\'t in the database yet')
    end,
  },
  {
    'enter takes a value in one line and what ends in a blank or a line break shows it',
    function()
      people()
      sql("update p set note = 'The mail to asa@example.com bounces. The one before that did not, and nobody knows why it does now' where id = 1")
      -- As wide as it is, and in a narrow window.
      for _, width in ipairs({ 80, 130 }) do
        local editor = rows_of(PEOPLE, { width = width })
        editor:keys('<Tab><Tab>A')
        editor:sees('Ctrl-C leaves it')
        editor:keys(' Done.<CR>')
        editor:sees('1 changed')
        assert(value_of(editor, 1, 3):find('now Done%.$'))
        world.close_all()
      end
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>A<C-j>')
      editor:sees('Enter new line')
      editor:keys('x<Tab>')
      -- The next value is open, and what is typed goes there.
      editor:sees('note  text')
      editor:keys('<C-c>')
      editor:sees('*Ada↵x')
      -- An end that nobody would see.
      editor:keys('j<S-Tab>A <CR>jA<C-j><Esc><CR>')
      editor:sees('*Eva␣')
      editor:sees('*Bo↵')
      editor:keys(':w<CR>')
      editor:sees('`name` ends with a space')
      editor:sees('`name` ends with a line break')
      editor:answers('<CR>')
      editor:sees_no('Save on')
      -- Also behind the end of the column.
      editor:keys('gg<Tab>A <CR>')
      editor:sees('…␣')
      equal(rows():match('\n(.*)'), BEFORE:match('\n(.*)'))
    end,
  },
  {
    'json gets lines and the frame says how to get out',
    function()
      local editor = rows_of('select id, detail from orders where id = 6', { width = 110 })
      editor:keys('<Tab>i')
      editor:sees('Enter new line · Esc Enter takes it · Tab next column')
      editor:keys('<Esc>')
      editor:sees('Enter or Esc takes it')
      -- The other keys are one away, and don't lose the text.
      editor:keys('g?')
      editor:sees('Changing a value')
      editor:keys('q')
      editor:sees_no('Changing a value')
      editor:keys('<CR>')
      editor:sees_no('Enter or Esc takes it')
      equal(changes(editor), 0)
    end,
  },
  {
    'typing begins at the letter under the cursor',
    function()
      people()
      sql("update p set name = 'Grcae Ü' where id = 1")
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>lli')
      editor:sees('Enter or Esc Esc takes it')
      editor:keys('1<CR>')
      editor:sees('*Gr1cae Ü')
      editor:keys('u0<Tab>llla2<CR>')
      editor:sees('*Grca2e Ü')
      editor:keys('u0<Tab>$T│hhhhhi3<CR>')
      editor:sees('*Grcae3 Ü')
      editor:keys('uA4<CR>')
      editor:sees('*Grcae Ü4')
      -- Numbers stand at the right, and JSON has other spaces than in the table.
      editor:keys('u')
      world.close_all()
      editor = rows_of('select id, detail from orders where id = 105')
      editor:keys('lla7<C-c>')
      editor:sees_no('leaves it')
      editor:keys('0lli')
      editor:sees('leaves it')
      equal(editor:lua([[return vim.api.nvim_win_get_cursor(0)[2] ]]), 1)
      editor:keys('<C-c>')
      editor:sees_no('leaves it')
      editor:keys('<Tab>t2li')
      editor:sees('leaves it')
      equal(editor:lua([[
        local at = vim.api.nvim_win_get_cursor(0)
        return vim.api.nvim_get_current_line():sub(at[2] + 1)
      ]]), '2.50')
    end,
  },
  {
    'a value can be written anew and copied into another cell',
    function()
      people()
      local editor = rows_of(PEOPLE)
      for _, key in ipairs({ 's', 'C' }) do
        editor:keys('gg0<Tab>' .. key .. 'New<CR>')
        editor:sees('*New ')
        editor:keys('u')
        editor:sees_no('not saved')
      end
      -- Nothing typed, and out again.
      editor:keys('s<C-c>')
      editor:sees_no('leaves it')
      equal(changes(editor), 0)
      editor:keys('ycjp')
      editor:sees('2 │*Ada')
      -- What was yanked in the file comes in too, without the end of the line.
      editor:keys('<C-w>kyy<C-w>jjp')
      editor:sees('*select * from p order by id;')
      equal(value_of(editor, 3, 2), PEOPLE .. ';')
      -- And what another program has copied since.
      editor:keys('yc')
      editor:sees('the value copied')
      editor:lua([[_G.outside = 'from outside']])
      editor:keys('jp')
      editor:sees('*from outside')
      -- A row is no value.
      editor:keys('yy')
      editor:sees('1 row as CSV')
      editor:keys('p')
      editor:sees('a whole row was copied. yp makes a new row like this one')
    end,
  },
  {
    'a copied null is null and what the terminal pastes goes into the value',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('j<Tab><Tab>yc')
      editor:sees('null copied')
      editor:keys('kp')
      editor:sees('1 │ Ada  │*<null>')
      editor:keys('\27[200~two\rlines\27[201~')
      editor:sees('*two↵lines')
      editor:keys('u')
      editor:sees('1 │ Ada  │*<null>')
      -- A copy of a line from a program ends with a line break.
      editor:keys('\27[200~one line\r\27[201~')
      editor:sees('*one line ')
      equal(value_of(editor, 1, 3), 'one line')
    end,
  },
  {
    'a selection gets one value and one step takes it back',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab><Tab>Vjjgn')
      editor:sees('3 │ Bo   │*<null>')
      editor:sees('2 changed')
      editor:keys('u')
      editor:sees_no('not saved')
      editor:keys('ggVjc')
      editor:sees('in 2 rows')
      editor:keys('both<CR>')
      editor:sees('2 changed')
      editor:sees('2 │ Eva  │*both')
      editor:keys('gg0<Tab>ycVjjjp')
      editor:sees('4 │*Ada')
      editor:sees('4 changed')
      editor:keys('ggVjU')
      editor:sees('2 changed')
      editor:sees('1 │ Ada  │ a')
      editor:keys('ggddVjs')
      editor:sees('leaves it')
      editor:keys('Z<CR>')
      editor:sees('2 │*Z')
      editor:sees('×  1 │ Ada')
    end,
  },
  {
    'the first line says what the keys do and the arrows go on after esc',
    function()
      people()
      local editor = rows_of(PEOPLE, { width = 80 })
      editor:keys('<Tab>A')
      editor:sees(' name  text')
      editor:sees('Enter or Esc Esc takes it')
      editor:sees('Ctrl-C leaves it as it was')
      editor:keys('X<Esc>')
      editor:sees('Enter or Esc takes it')
      editor:keys('<Down>')
      editor:sees('*AdaX')
      editor:sees('row 2 · name')
      editor:sees('Ctrl-S saves')
      -- A null can be seen while it is open.
      editor:keys('<Tab>i')
      editor:sees('leaves it')
      editor:sees('2 │ Eva  │ <null>')
      editor:keys('<Esc>')
      editor:sees('Up Down too')
      editor:keys(':q!<CR>')
      editor:sees('Ctrl-S saves')
      editor:keys('AX<Esc>')
      editor:sees('Up Down too')
      editor:keys(':q!<CR>')
      editor:sees('Ctrl-S saves')
      equal(changes(editor), 1)
      editor:keys('AX<Esc>')
      editor:sees('Up Down too')
      editor:keys('ZQ')
      editor:sees('Ctrl-S saves')
      equal(changes(editor), 1)
      editor:keys('AX<Esc>')
      editor:sees('Up Down too')
      editor:keys(':q<CR>')
      editor:sees('2 changed')
      equal(editor:lua([[return vim.v.errmsg]]), '')
    end,
  },
  {
    'no setting of the user changes what is typed',
    function()
      people()
      local editor = rows_of(PEOPLE, {
        before = [[
          vim.o.textwidth = 20
          vim.o.wrapmargin = 40
          vim.o.formatoptions = 'tcqan'
          vim.o.expandtab = true
          vim.o.shiftwidth = 4
          vim.o.autoindent = true
          vim.o.smartindent = true
          vim.cmd('iabbrev teh the')
          vim.keymap.set('i', 'x', 'y')
          vim.keymap.set('i', '(', '()<Left>')
          vim.keymap.set('i', 'jk', '<Esc>')
          vim.api.nvim_create_autocmd('BufEnter', { callback = function(event)
            vim.keymap.set('i', '{', '{}<Left>', { buffer = event.buf })
          end })
        ]],
      })
      local text = 'teh x (a long text of several words, that goes on { and on teh end'
      editor:keys('<Tab>s')
      editor:sees('leaves it')
      editor:keys(text .. ' ')
      editor:keys('<C-j>  {<C-v><Tab>b<C-j>c<Esc>')
      editor:sees('i goes on typing')
      editor:keys('<CR>')
      editor:sees('1 changed')
      equal(value_of(editor, 1, 2), text .. ' \n  {\tb\nc')
      -- But fingers that know `jk` for Esc still do.
      editor:keys('jAZjk')
      editor:sees('i goes on typing')
      editor:keys('<CR>')
      editor:sees('*EvaZ')
    end,
  },
  {
    'nothing replaces the rows while somebody types',
    function()
      people()
      -- Each run waits until the test lets it go on.
      local editor = rows_of('select p.*, pg_advisory_lock_shared(77)::text as x, pg_advisory_unlock_shared(77) as y from p order by id', { width = 130 })
      local holder = world.with('shop', 'select pg_advisory_lock(77);\nselect pg_advisory_unlock(77);\n')
      holder:keys('<CR>')
      holder:sees('1 row')
      editor:keys('<C-w>k<CR>')
      editor:sees('running')
      editor:keys('<C-w>j0<Tab>Atyped')
      editor:sees('leaves it')
      holder:keys('j<CR>')
      editor:is_done()
      editor:sees('Adatyped')
      editor:keys(' on<CR>')
      editor:sees('*Adatyped on')
      editor:sees('Its rows are in the next tab')
      editor:keys('L')
      editor:sees_no('*Adatyped on')
      editor:sees('i change')
      editor:keys('H')
      editor:sees('*Adatyped on')
      -- A save runs the statement again. Without a change, its rows come once nobody types.
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      holder:keys('k<CR>')
      holder:is_done()
      editor:answers('y')
      editor:sees('running')
      editor:keys('jA')
      editor:sees('leaves it')
      holder:keys('j<CR>')
      editor:is_done()
      editor:keys('<C-c>')
      editor:sees('i change')
      editor:sees('row 2 · name')
      equal(rows(), (BEFORE:gsub('Ada', 'Adatyped on')))
    end,
  },
  {
    'keys right after the yes go into the value and not into the file',
    function()
      people()
      local editor = rows_of('select p.*, 1 as one from p order by id')
      editor:keys('<Tab>AX<CR>:w<CR>')
      editor:sees('Save on shop')
      editor:answers('yjAquick<CR>')
      editor:sees('*Evaquick')
      equal(editor:lua([[return vim.api.nvim_buf_get_lines(require('querent.buffers').tabs()[1], 0, -1, false)]]), {
        'select p.*, 1 as one from p order by id;',
      })
      equal(rows(), (BEFORE:gsub('Ada', 'AdaX')))
    end,
  },
  {
    'leaving from the window of a value takes it and asks',
    function()
      for _, command in ipairs({ 'wqa', 'xa', 'qa' }) do
        people()
        local editor = rows_of(PEOPLE)
        editor:keys('<Tab>AX<Esc>')
        editor:sees('i goes on typing')
        editor:keys(':' .. command .. '<CR>')
        editor:sees('Leave Neovim')
        editor:answers('s')
        editor:sees("name = 'AdaX'")
        editor:answers('y')
        assert(editor:has_ended())
        equal(rows(), (BEFORE:gsub('Ada', 'AdaX')))
      end
    end,
  },
  {
    'whoever stays at the question about the transaction sees the rows from before again',
    function()
      people()
      local editor = world.with('shop', 'begin;\n' .. PEOPLE .. ';\nselect 77 as other;\n')
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:keys('j<CR>')
      editor:sees('row 1 ')
      editor:is_done()
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      editor:keys('<C-w>kj<CR>')
      editor:sees('other')
      editor:is_done()
      editor:sees_no('*AdaX')
      for _, keys in ipairs({ ':qa<CR>', ':q<CR>', ':Querent close<CR>', ':Querent connect live<CR>' }) do
        editor:keys(keys)
        editor:sees('Throw them away')
        editor:sees('*AdaX')
        editor:answers('d')
        editor:sees('has an open transaction')
        editor:answers('<CR>')
        editor:sees_no('has an open transaction')
        editor:sees_no('*AdaX')
        editor:sees('77')
      end
      -- Whoever stays because of the rows looks at them.
      editor:keys(':Querent close<CR>')
      editor:sees('Throw them away')
      editor:answers('<CR>')
      editor:sees_no('Throw them away')
      editor:sees('*AdaX')
      -- A window that wasn't there is gone again.
      editor:keys('<C-w>jq')
      editor:sees_no('*AdaX')
      editor:keys(':Querent close<CR>')
      editor:sees('Throw them away')
      editor:answers('d')
      editor:sees('has an open transaction')
      editor:answers('<CR>')
      editor:sees_no('has an open transaction')
      editor:sees_no('*AdaX')
      equal(editor:lua('return #vim.api.nvim_tabpage_list_wins(0)'), 1)
    end,
  },
  {
    'rolling back also gives up the rows that somebody wanted to save, and says so before',
    function()
      people()
      for _, keys in ipairs({ ':Querent connect reports<CR>', ':qa<CR>' }) do
        local editor = world.with('shop', 'begin;\n' .. PEOPLE .. ';\n')
        editor:keys('<CR>')
        editor:sees('transaction open')
        editor:is_done()
        editor:keys('j<CR>')
        editor:sees('row 1 ')
        editor:keys('<C-w>j')
        editor:sees('i change')
        editor:keys('<Tab>AX<CR>')
        editor:sees('*AdaX')
        editor:keys('<C-w>k' .. keys)
        editor:sees('Throw them away')
        editor:answers('s')
        editor:sees('Roll back: undo them, and the rows aren\'t saved either')
        editor:answers('r')
        if keys == ':qa<CR>' then
          assert(editor:has_ended())
        else
          editor:sees(' reports ')
          editor:sees_no('*AdaX')
          equal(editor:screen():find('Save on shop', 1, true), nil)
        end
        equal(rows(), BEFORE)
      end
    end,
  },
  {
    'nothing happens before the last question is answered',
    function()
      people()
      local editor = world.with('shop', 'begin;\n' .. PEOPLE .. ';\n')
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:keys('j<CR>')
      editor:sees('row 1 ')
      editor:keys('<C-w>j')
      editor:sees('i change')
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      local function stays()
        editor:sees('Throw them away')
        editor:answers('d')
        editor:sees('has an open transaction')
        editor:answers('<CR>')
        editor:sees_no('has an open transaction')
        editor:sees('*AdaX')
        editor:sees('transaction open')
      end
      editor:keys(':qa<CR>')
      stays()
      editor:keys('<C-w>k:Querent close<CR>')
      stays()
      editor:keys(':Querent connect live<CR>')
      stays()
      -- A file that isn't saved keeps Neovim, so there is nothing to ask.
      editor:keys('<C-w>kox<Esc>:qa<CR>')
      editor:sees('has changes that aren\'t saved')
      equal(editor:screen():find('Throw them away', 1, true), nil)
      editor:sees('*AdaX')
      editor:keys('u:qa<CR>')
      editor:sees('Throw them away')
      editor:answers('d')
      editor:sees('has an open transaction')
      editor:answers('r')
      assert(editor:has_ended())
    end,
  },
  {
    'staying with changed rows keeps the windows and the cursor where they were',
    function()
      people()
      local function places(editor)
        return editor:lua([[
          local list = {}
          for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
            if vim.api.nvim_win_get_config(window).relative == '' then
              local name = vim.fs.basename(vim.api.nvim_buf_get_name(vim.api.nvim_win_get_buf(window)))
              local size = vim.api.nvim_win_get_height(window) .. 'x' .. vim.api.nvim_win_get_width(window)
              table.insert(list, { name, vim.w[window].querent or 'file', size })
            end
          end
          return { list, vim.fs.basename(vim.api.nvim_buf_get_name(0)), vim.api.nvim_win_get_cursor(0) }
        ]])
      end
      local function stays(editor, keys, answers)
        local before = places(editor)
        editor:keys(keys)
        editor:sees('Leave Neovim')
        for _, answer in ipairs(answers) do
          editor:sees(answer[1])
          editor:answers(answer[2])
          editor:sees_no(answer[1])
        end
        local after
        vim.wait(3000, function()
          after = places(editor)
          return vim.deep_equal(after, before)
        end, 50)
        equal(after, before, keys .. ' and ' .. answers[#answers][2])
        editor:sees('*AdaX')
      end
      local enter, escape = { { 'Throw them away', '<CR>' } }, { { 'Throw them away', '<Esc>' } }
      local no = { { 'Throw them away', 's' }, { 'Save on shop', '<CR>' } }
      for _, has_list in ipairs({ false, true }) do
        local editor = rows_of(PEOPLE)
        editor:keys('<Tab>AX<CR>')
        editor:sees('*AdaX')
        editor:keys('3<C-w>-<C-w>k')
        if has_list then
          editor:command('Querent')
          editor:sees('shop PostgreSQL')
          editor:keys('5<C-w>><C-w>l<C-w>k')
        end
        editor:until_true([[return vim.bo.filetype == 'sql']])
        equal(places(editor)[2]:match('%.sql$'), '.sql')
        for _, keys in ipairs({ ':q<CR>', ':qa<CR>', 'ZZ', ':wq<CR>', ':x<CR>' }) do
          stays(editor, keys, enter)
        end
        stays(editor, ':q<CR>', escape)
        stays(editor, ':q<CR>', no)
        stays(editor, ':qa<CR>', no)
        -- From the rows too, and with another file.
        editor:goes_to_results()
        stays(editor, ':qa<CR>', enter)
        editor:keys('<C-w>k')
        editor:command('edit ' .. world.file('second.sql', 'select 2;\n'))
        editor:command('Querent connect shop')
        editor:sees('second.sql shop')
        editor:command('buffer #')
        editor:until_true([[return not vim.api.nvim_buf_get_name(0):find('second')]])
        editor:sees('*AdaX')
        stays(editor, ':qa<CR>', enter)
        stays(editor, ':qa<CR>', no)
        world.close_all()
      end
    end,
  },
  {
    'after the first Esc, a key for another window takes the value and goes there at once',
    function()
      people()
      local editor = rows_of(PEOPLE, { env = world.fresh_home() })
      local function place()
        return editor:lua('return { vim.w.querent or "file", vim.api.nvim_win_get_cursor(0) }')
      end
      editor:keys('<C-w>k')
      editor:until_true('return vim.w.querent == nil')
      local file = place()
      editor:keys('<C-w>j<Tab>AX')
      editor:sees('Esc Esc takes it')
      -- All at once, as somebody types it.
      editor:keys('<Esc><C-w>k')
      editor:sees('*AdaX')
      editor:until_true('return vim.w.querent == nil')
      equal(place(), file)
      equal(value_of(editor, 1, 2), 'AdaX')
      editor:keys('<C-w>jAY')
      editor:sees('Esc Esc takes it')
      editor:keys('<Esc>gh')
      editor:sees('Type to search')
      editor:keys('<Esc>')
      editor:sees_no('Type to search')
      editor:sees('*AdaXY')
      equal(place()[1], 'results')
      editor:keys('AZ<Esc>gb')
      editor:sees('Results')
      editor:keys('<Esc>')
      editor:sees('*AdaXYZ')
      -- While typing, the key is the one of insert mode.
      editor:keys('A one<C-w><CR>')
      editor:sees('*AdaXYZ␣')
      equal(rows(), BEFORE)
    end,
  },
  {
    'keys that close a window close only that of the value, and a number stays with its key',
    function()
      people()
      local editor = world.with('shop', 'select 1 as first;\nselect 2 as second;\n' .. PEOPLE .. ';\n')
      for _, name in ipairs({ 'first', 'second', 'name' }) do
        editor:keys('<CR>')
        editor:sees(' ' .. name .. ' ')
        editor:is_done()
        editor:keys('j')
      end
      editor:keys('<C-w>j')
      editor:sees('i change')
      local count = editor:lua('return #vim.api.nvim_list_wins()')
      for index, keys in ipairs({ '<C-w>c', '<C-w>q', '<C-w><C-q>' }) do
        editor:keys('gg0<Tab>A' .. index)
        editor:sees('Esc Esc takes it')
        editor:keys('<Esc>' .. keys)
        editor:sees('*Ada' .. ('123'):sub(1, index))
        editor:until_true('return vim.w.querent == "results"')
        equal(editor:lua('return #vim.api.nvim_list_wins()'), count, keys)
      end
      -- Ctrl-W and then nothing leaves the window open.
      editor:keys('A4')
      editor:sees('Esc Esc takes it')
      editor:keys('<Esc><C-w><Esc>')
      vim.wait(200)
      editor:sees('i goes on typing')
      editor:keys('1gb')
      editor:sees(' first ')
      editor:keys('3gb')
      editor:sees('*Ada1234')
      editor:keys('A5')
      editor:sees('Esc Esc takes it')
      local height = editor:lua('return vim.api.nvim_win_get_height(require("querent.results").window())')
      editor:keys('<Esc><C-w>3-')
      editor:sees('*Ada12345')
      editor:until_true('return vim.api.nvim_win_get_height(require("querent.results").window()) == ...', height - 3)
      editor:keys('A6')
      editor:sees('Esc Esc takes it')
      editor:keys('<Esc>3<C-w>+')
      editor:until_true('return vim.api.nvim_win_get_height(require("querent.results").window()) == ...', height)
      equal(value_of(editor, 1, 2), 'Ada123456')
    end,
  },
  {
    'rows with changes go only when new ones come',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      sql('alter table p rename to p2')
      editor:keys('<C-w>k<CR>')
      editor:sees('Run it again')
      editor:answers('d')
      editor:sees('does not exist')
      editor:keys('<C-w>jH')
      editor:sees('*AdaX')
      sql('alter table p2 rename to p')
      editor:keys('<C-w>k<CR>')
      editor:sees('Run it again')
      editor:answers('d')
      editor:sees_no('*AdaX')
      editor:sees_no('not saved')
    end,
  },
  {
    'edit with force takes back all changes and quit with force hides the rows',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>jdd')
      editor:sees('1 changed, 1 deleted')
      editor:keys(':e!<CR>')
      editor:sees('Take back all changes')
      editor:answers('<CR>')
      editor:sees_no('Take back all changes')
      editor:sees('*AdaX')
      editor:keys(':e!<CR>')
      editor:sees('Take back all changes')
      editor:answers('y')
      editor:sees_no('not saved')
      editor:sees('2 │ Eva')
      editor:sees('row 2 · name')
      -- Even that can be undone.
      editor:keys('u')
      editor:sees('*AdaX')
      for _, keys in ipairs({ ':q!<CR>', 'ZQ', ':q<CR>' }) do
        editor:keys(keys)
        editor:sees_no('*AdaX')
        editor:command('Querent results')
        editor:sees('*AdaX')
        editor:keys('<C-w>j')
        editor:sees('Ctrl-S saves')
      end
      editor:keys('uu:e!<CR>')
      editor:sees_no('*AdaX')
      equal(editor:lua([[return vim.v.errmsg]]), '')
      equal(rows(), BEFORE)
    end,
  },
  {
    'marks and the key stay when the columns scroll away',
    function()
      sql('drop table if exists wide')
      local columns = {}
      for number = 1, 30 do
        columns[number] = ("'value %d'::text as field_%d"):format(number, number)
      end
      sql('create table wide as select g as id, ' .. table.concat(columns, ', ') .. ' from generate_series(5, 7) g')
      sql('alter table wide add primary key (id)')
      local editor = rows_of('select * from wide order by id')
      editor:keys('dd')
      editor:keys('j5000l')
      editor:sees('id 6 · field_30 text')
      editor:sees('×')
      editor:keys('k')
      editor:sees('id 5 · field_30 text')
      equal(editor:screen():find('~', 1, true) ~= nil, true)
      equal(#vim.tbl_filter(function(line)
        return line:find('^~') ~= nil and line:find('value') ~= nil
      end, editor:lines()), 0)
    end,
  },
  {
    'a table is scrolled to the side only as far as it has to be',
    function()
      sql('drop table if exists guests')
      sql("create table guests (id int generated by default as identity primary key, name text not null, email text, city text, note text)")
      sql("insert into guests (name, email, city, note) select 'Grace Hopper', 'admiral.hopper@example.com', 'New York', 'a note' from generate_series(1, 5)")
      local function left(editor)
        return editor:lua([[
          return vim.api.nvim_win_call(require('querent.results').window(), function()
            return vim.fn.winsaveview().leftcol
          end)
        ]])
      end
      -- With the list of connections at the side, as somebody works all day. The rows fit,
      -- but not while `<default>` stands in a new one.
      local editor = rows_of('select * from guests order by id', { width = 107 })
      editor:command('Querent')
      editor:sees('Connections')
      editor:lua([[vim.api.nvim_set_current_win(require('querent.results').window())]])
      editor:keys('oAda<Tab><Tab>')
      editor:sees('city  text')
      editor:keys('Rome<Tab>')
      editor:sees('note  text')
      editor:keys('Hello<CR>')
      editor:sees('│ Hello')
      local needed = left(editor)
      assert(needed > 0 and needed < 8, needed)
      editor:keys('<S-Tab>')
      editor:sees('· city')
      equal(left(editor), 0)
      editor:sees('+ <default> │')
      editor:keys('<Tab>')
      editor:sees('· note')
      equal(left(editor), needed)
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(left(editor), 0)
      editor:sees('6 │ Ada')
      world.close_all()

      -- Where not all of it fits, the table goes back as soon as it can.
      editor = rows_of('select *, email as mail from guests order by id', { width = 60 })
      editor:keys('$')
      editor:sees('id 1 · mail')
      local at_mail = left(editor)
      editor:keys('<S-Tab>')
      editor:sees('id 1 · note')
      local at_note = left(editor)
      assert(at_note > 0 and at_note < at_mail, vim.inspect({ at_note, at_mail }))
      -- In a small window there is no room for more than which row it is.
      editor:command('Querent')
      editor:sees('Connections')
      editor:lua([[vim.api.nvim_set_current_win(require('querent.results').window())]])
      editor:sees('id 1 ')
      editor:command('Querent')
      editor:sees_no('Connections')
      editor:lua([[vim.api.nvim_set_current_win(require('querent.results').window())]])
      editor:keys('0<Tab>')
      editor:sees('row 1 · name')
      equal(left(editor), 0)
      -- Who scrolls to the side means it.
      editor:keys('12zl')
      editor:until_true([[return vim.fn.winsaveview().leftcol == 12]])
      editor:keys('j')
      editor:sees('id 2 · name')
      equal(left(editor), 12)
    end,
  },
  {
    'undo goes to what it has undone',
    function()
      people()
      sql("insert into p select g, 'n', 'n' from generate_series(5, 300) g")
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      editor:keys('G0')
      editor:sees('row 300 · id')
      editor:keys('u')
      editor:sees('row 1 · name')
      editor:sees_no('not saved')
    end,
  },
  {
    'a table without a key takes new rows and says why nothing else',
    function()
      people()
      sql('drop table if exists no_key')
      sql('create table no_key (a int, b text)')
      sql("insert into no_key values (1, 'x')")
      local editor = rows_of('select * from no_key', { is_fixed = true })
      editor:sees('o add a row')
      editor:keys('i')
      editor:sees('`no_key` has no primary key')
      editor:answers('o2<Tab>y<CR>')
      editor:sees('1 new, not saved')
      editor:keys('yp')
      editor:sees('2 new, not saved')
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('2 rows saved')
      equal(sql('select count(*) from no_key'), '3')
      editor:keys('gg')
      editor:answers('dd')
      editor:sees('`no_key` has no primary key')
      world.close_all()
      editor = rows_of('select note, count(*) from p group by note', { is_fixed = true })
      editor:keys('i')
      editor:sees('stand for several rows')
    end,
  },
  {
    'the window that shows a value saves too and offers only what works',
    function()
      people()
      local editor = rows_of('select id, name, upper(name) as loud from p order by id')
      editor:keys('<Tab>AX<CR><Tab><CR>')
      editor:sees('q closes')
      equal(editor:screen():find('i changes it', 1, true), nil)
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('ADAX')
    end,
  },
  {
    'other files show that their rows are not saved',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>AX<CR>')
      editor:sees('*AdaX')
      editor:keys('<C-w>k')
      editor:command('edit ' .. world.file('other.sql', 'select 1;\n'))
      editor:command('Querent connect shop')
      editor:sees('.sql~')
      assert(editor:lines()[1]:find('1 sql%d+%.sql~'), editor:lines()[1])
    end,
  },
  {
    'no letter gets lost or becomes a key after c',
    function()
      people()
      local editor = rows_of(PEOPLE)
      -- However slowly this computer gives the keys on.
      editor:lua([[require('querent.util').PAUSE = 60000000000]])
      -- On one value, `c` alone only says what to press, whatever comes behind it.
      for _, word in ipairs({ 'cancelled', 'west', 'done', 'open', 'delete', '15', 'cnew', 'wnew', 'iwnew' }) do
        editor:keys('gg0<Tab>')
        editor:types('c' .. word)
        editor:sees('`s` writes a new value')
        equal(changes(editor), 0, word)
        equal(editor:lua([[return vim.api.nvim_get_mode().mode]]), 'n', word)
        editor:lua([[require('querent.util').clear_message()]])
        editor:keys('<Esc>')
        vim.wait(100)
      end
      -- The same all at once, and in the window that shows the whole value.
      editor:keys('gg0<Tab>ccnew<CR>')
      editor:sees('`s` writes a new value')
      editor:keys('<Esc><CR>')
      editor:sees('i changes it')
      editor:keys('cwest')
      editor:sees('`s` writes a new value')
      editor:keys('<Esc>')
      vim.wait(100)
      editor:keys('swest<CR>')
      editor:sees('1 │*west')
      editor:keys('u')
      editor:sees_no('not saved')
      -- In selected rows it begins at once, at any speed.
      for _, word in ipairs({ 'done', 'both', 'used', 'open', '0.5', 'cwd' }) do
        for _, is_slow in ipairs({ true, false }) do
          editor:keys('gg0<Tab>')
          editor:keys('Vj')
          if is_slow then
            editor:types('c' .. word)
            editor:keys('<CR>')
          else
            editor:keys('c' .. word .. '<CR>')
          end
          editor:sees('2 │*' .. word)
          equal({ value_of(editor, 1, 2), value_of(editor, 2, 2), changes(editor) }, { word, word, 2 })
          equal({ value_of(editor, 1, 1), value_of(editor, 1, 3) }, { vim.NIL, vim.NIL }, word)
          editor:keys('u')
          editor:sees_no('not saved')
        end
      end
      -- All at once, the keys behind the first one are waiting when it takes the selection.
      for _, case in ipairs({ { 'gndd', '1 changed, 1 deleted' }, { 'yjdd', '1 deleted' }, { 'dj', '2 deleted' } }) do
        editor:keys('gg0<Tab>')
        editor:sees('row 1 · name')
        editor:keys('Vj' .. case[1])
        editor:sees(case[2])
        editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
        editor:keys(':e!<CR>')
        editor:sees('Take back all changes')
        editor:answers('y')
        editor:sees_no('not saved')
      end
      -- Other keys with two letters wait for the second one as long as it takes, and take no other.
      editor:keys('y')
      vim.wait(1200)
      editor:keys('c')
      editor:sees('the value copied')
      editor:keys('gg')
      editor:types('dr')
      editor:sees('dd deletes the row')
      editor:keys('<Esc>')
      vim.wait(100)
      editor:types('goods')
      editor:sees('gn sets null')
      editor:keys('<Esc>')
      -- With a count and a register, and slower than Neovim waits.
      editor:keys('3g')
      vim.wait(1200)
      editor:keys('g')
      editor:sees('row 3 · ')
      editor:keys('"ay')
      vim.wait(1200)
      editor:keys('c')
      editor:until_true([[return vim.fn.getreg('a') == 'Bo']])
      editor:keys('Vjg')
      vim.wait(1200)
      editor:keys('n')
      editor:sees('2 changed')
      editor:keys('u')
      editor:sees_no('not saved')
      editor:keys('gg')
      equal(changes(editor), 0)
      editor:keys('<Esc>')
      vim.wait(100)
      editor:keys('2dd')
      editor:sees('2 deleted')
      equal(rows(), BEFORE)
    end,
  },
  {
    'a line that was copied as a whole comes without its end',
    function()
      people()
      local editor = rows_of(PEOPLE)
      -- With `p`, from another program.
      editor:lua([[_G.outside = 'Emre\n']])
      editor:keys('<Tab>p')
      editor:sees('1 │*Emre ')
      equal(value_of(editor, 1, 2), 'Emre')
      -- With a paste of the terminal, on a value and into an open one.
      editor:keys('j\27[200~Mei\r\27[201~')
      editor:sees('2 │*Mei ')
      equal(value_of(editor, 2, 2), 'Mei')
      editor:keys('js')
      editor:sees('Enter or Esc Esc takes it')
      editor:keys('\27[200~Chen\r\27[201~')
      editor:sees('Chen')
      editor:keys('<CR>')
      editor:sees('3 changed')
      equal(value_of(editor, 3, 2), 'Chen')
      editor:lua([[vim.fn.setreg('a', 'Reg\n')]])
      editor:keys('jA<C-r>a<CR>')
      editor:sees('4 changed')
      equal(value_of(editor, 4, 2), 'CyReg')
      -- Into several rows.
      editor:keys('gg0<Tab>Vjj\27[200~all\r\27[201~')
      editor:sees('3 │*all ')
      equal({ value_of(editor, 1, 2), value_of(editor, 3, 2) }, { 'all', 'all' })
      -- Several lines stay several lines.
      editor:keys('gg\27[200~one\rtwo\27[201~')
      editor:sees('1 │*one↵two')
      -- A word that was deleted in the file wasn't copied.
      editor:lua([[_G.outside = 'from the browser']])
      editor:keys('<C-w>kdw<C-w>jp')
      editor:sees('*from the browser')
      equal(rows(), BEFORE)
    end,
  },
  {
    'after tab the value is selected and typing replaces it',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('sNew<Tab>')
      -- Neovim drops what is typed but not read yet when Ctrl-C comes.
      editor:sees('typing replaces it')
      editor:keys('<C-c>u')
      editor:sees_no('not saved')
      editor:keys('gg0i7<Tab>')
      editor:sees('typing replaces it')
      editor:keys('Émile<Tab>')
      editor:sees('*Émile')
      -- An arrow keeps it.
      editor:keys('<Left>x<CR>')
      editor:sees('*xa')
      -- Nothing typed is nothing changed, and the backspace empties.
      editor:keys('j0A<Tab>')
      editor:sees('typing replaces it')
      editor:keys('<Tab>')
      editor:sees('note  text')
      editor:keys('<C-c>')
      editor:keys('j0A<Tab><BS><CR>')
      editor:sees('3 │*')
      equal({ value_of(editor, 1, 2), value_of(editor, 1, 3), value_of(editor, 2, 2), value_of(editor, 3, 2) }, { 'Émile', 'xa', vim.NIL, '' })
      editor:keys('j0A<Tab><Right>!<S-Tab>')
      editor:sees('*Cy!')
      editor:keys('<Tab>one')
      editor:types('two')
      editor:keys('<BS><CR>')
      editor:sees('*onetw')
      equal(rows(), BEFORE)
    end,
  },
  {
    'a copied column goes into the rows line by line',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>Vjj\27[200~x\ry\rz\r\27[201~')
      editor:sees('3 rows got one line each')
      equal({ value_of(editor, 1, 2), value_of(editor, 2, 2), value_of(editor, 3, 2) }, { 'x', 'y', 'z' })
      editor:keys('u')
      editor:sees_no('not saved')
      -- Another number of lines isn't plain.
      editor:lua([[_G.outside = 'x\ny\n']])
      editor:keys('gg0<Tab>Vjjp')
      editor:sees('What was copied has 2 lines, and 3 rows are selected.')
      editor:answers('<CR>')
      editor:sees_no('What was copied')
      equal(changes(editor), 0)
      editor:keys('Vkkp')
      editor:sees('What was copied has 2 lines')
      editor:answers('w')
      editor:sees('3 changed')
      equal(value_of(editor, 2, 2), 'x\ny')
      equal(rows(), BEFORE)
    end,
  },
  {
    'the question shows a slip in many rows and what is different in a long text',
    function()
      people()
      sql("insert into p select g, 'n', 'n' from generate_series(5, 40) g")
      local long = 'It takes ten seconds to open a customer. '
      sql(("update p set note = '%sThis is very solw. %s' where id = 1"):format(long, long))
      local editor = rows_of(PEOPLE, { width = 120, height = 45 })
      editor:keys('<Tab>jV30js')
      editor:sees('in 31 rows')
      editor:keys('same<CR>')
      editor:sees('*same')
      editor:keys('10Gsslip<CR>')
      editor:sees('*slip')
      editor:keys(':w<CR>')
      editor:sees("name: 'same' in 30 rows, 'slip' in 1 row")
      -- No gaps between short statements.
      local lines = vim.tbl_filter(function(line)
        return line:find('  update public.p set', 1, true)
      end, editor:lines())
      assert(#lines > 20, #lines)
      editor:answers('<CR>')
      editor:sees_no('Save on')
      editor:keys(':e!<CR>')
      editor:sees('Take back')
      editor:answers('y')
      editor:sees_no('not saved')
      editor:keys('gg0<Tab><Tab>i')
      editor:sees('Ctrl-C leaves it')
      editor:keys('<Esc>:s/solw/slow/<CR>')
      editor:keys('<CR>')
      editor:sees('1 changed')
      editor:keys('o99<Tab>Ada<Tab>x<CR>')
      editor:sees('1 new')
      editor:keys(':w<CR>')
      -- The old one around the place that is different, the new one in full.
      editor:sees(' This is very solw. It takes ten se… (as it was read)')
      editor:sees("id: '99' · name: 'Ada' · note: 'x'")
      local shown = editor:lua([[
        local found = {}
        for _, window in ipairs(vim.api.nvim_list_wins()) do
          local buffer = vim.api.nvim_win_get_buf(window)
          for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(buffer, -1, 0, -1, { details = true })) do
            if mark[4].hl_group == 'QuerentChanged' then
              local line = vim.api.nvim_buf_get_lines(buffer, mark[2], mark[2] + 1, false)[1]
              table.insert(found, line:sub(mark[3] + 1, mark[4].end_col))
            end
          end
        end
        return found
      ]])
      assert(vim.list_contains(shown, 'slow.'), vim.inspect(shown))
      local text = editor:screen():gsub('│%s*\n[^│]*│', ' '):gsub('%s+', ' ')
      local _, count = text:gsub('It takes ten seconds', '')
      equal(count >= 2, true, 'the new value is there in full')
      editor:answers('y')
      editor:sees('2 rows saved')
    end,
  },
  {
    'the keys of other programs save and select',
    function()
      people()
      local editor = rows_of(PEOPLE, { width = 80 })
      editor:keys('<S-Down>')
      editor:until_true([[return vim.api.nvim_get_mode().mode == 'V']])
      editor:keys('<S-Down><S-Up>')
      editor:keys('gn')
      editor:sees('2 changed')
      editor:keys('u0<Tab>AX<C-s>')
      editor:sees('Save on shop')
      editor:answers('<CR>')
      editor:sees_no('Save on shop')
      editor:keys('<C-s>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      -- In a small window, how to take a value counts more than how to go on.
      editor:keys('gg0<Tab>i<C-j>')
      editor:sees('Esc Enter takes it')
      assert(editor:lines()[16]:find('Esc Enter takes it') or editor:screen():find('name  text%s+[^\n]*Esc Enter takes it'), editor:screen())
      editor:keys('<C-c>')
      -- Nothing breaks below the keys.
      editor:keys('g?')
      editor:sees('Ctrl-S')
      equal(editor:screen():find('@@@', 1, true), nil)
    end,
  },
  {
    'a new row begins with the first value that the database does not give',
    function()
      sql('drop table if exists log')
      sql("create table log (at timestamp default now(), line text)")
      sql("insert into log (line) values ('x')")
      local editor = rows_of('select * from log', { is_fixed = true })
      editor:sees('o add a row')
      editor:keys('ohello<CR>')
      editor:sees('+ <default>')
      editor:sees('│ hello')
      equal(value_of(editor, 2, 2), 'hello')
    end,
  },
  {
    'the cursor stays in its column and on its letter when the columns get wider',
    function()
      --- Where the cursor is, as the plugin sees it, and the letter below it on the screen.
      local function at(editor)
        return editor:lua([[
          local place = require('querent.results').place()
          local byte = vim.api.nvim_win_get_cursor(place.window)[2] + 1
          local line = vim.api.nvim_buf_get_lines(vim.api.nvim_win_get_buf(place.window), place.row + 1, place.row + 2, false)[1]
          return { place.row, place.column, place.letters, line:sub(byte, byte) }
        ]])
      end
      local function fresh()
        world.close_all()
        sql('drop table if exists narrow')
        sql('create table narrow (id int generated by default as identity primary key, name text, email text, qty int)')
        sql("insert into narrow (name, email, qty) values ('Åsa', 'abc@x', 5), ('Bo', 'def@x', 6), ('Cy', 'ghi@x', 7)")
        local editor = rows_of('select * from narrow order by id')
        editor:keys('j<Tab><Tab>ll')
        editor:sees('row 2 · email')
        equal(at(editor), { 2, 3, 2, 'f' })
        return editor
      end
      -- A copy, a new value in it at once, and back.
      local editor = fresh()
      editor:keys('yp')
      editor:sees('1 new')
      equal(at(editor), { 4, 3, 2, 'f' })
      editor:keys('sNEW<CR>')
      editor:sees('NEW')
      equal({ value_of(editor, 4, 2), value_of(editor, 4, 3) }, { 'Bo', 'NEW' })
      editor:keys('U')
      editor:sees_no('not saved')
      equal({ at(editor)[1], at(editor)[2] }, { 3, 3 })
      -- A new row, and each way out of it.
      for _, back in ipairs({ 'u', 'U', 'dd' }) do
        editor = fresh()
        editor:keys('o<C-c>')
        editor:sees('1 new')
        editor:keys('<Tab>')
        editor:sees('new row · email')
        editor:keys(back)
        editor:sees_no('not saved')
        equal(at(editor)[2], 3, back)
      end
      editor:keys('<C-r>')
      -- A longer value in a column at the left, undone and done again.
      editor = fresh()
      editor:keys('<S-Tab>A and a much longer name<CR>')
      editor:sees('1 changed')
      editor:keys('<Tab>ll')
      editor:until_true([[return require('querent.results').place().letters == 2]])
      equal(at(editor), { 2, 3, 2, 'f' })
      editor:keys('gg')
      editor:keys('u')
      editor:sees_no('not saved')
      editor:keys('gg<Tab>')
      editor:sees('row 1 · ')
      editor:keys('<C-r>')
      editor:sees('1 changed')
      equal(at(editor)[2], 2, 'it goes to what it has changed')
      -- While the cursor is somewhere else.
      editor = fresh()
      editor:lua([[
        local edit = require('querent.edit')
        local results = require('querent.results')
        local tab = require('querent.buffers').current_session().current
        results.go_to_cell(tab, 1, 2)
        edit.put('a name that needs much more room', edit.place_for())
        results.go_to_cell(tab, 2, 4)
        edit.undo()
        results.go_to_cell(tab, 2, 4)
        edit.redo()
        results.go_to_cell(tab, 2, 4)
      ]])
      editor:sees('row 2 · qty')
      equal(at(editor)[2], 4)
      -- A conflict makes the column of somebody else's value wider.
      editor = fresh()
      editor:keys('<Tab>s60<CR>')
      editor:sees('*60')
      editor:keys('<S-Tab><S-Tab>s1<CR>')
      editor:sees('*1')
      editor:keys('<Tab>ll')
      sql("update narrow set name = 'a long name that somebody else has given' where id = 2")
      editor:keys('<C-s>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('somebody else has given')
      equal({ at(editor)[1], at(editor)[2] }, { 2, 2 }, 'it goes to the problem')
      editor:keys('<Tab>ll')
      editor:keys('<C-s>')
      editor:sees('gets lost')
      editor:answers('y')
      editor:sees('1 row saved')
      equal(at(editor), { 2, 3, 2, 'f' })
      -- Rows that come again are narrower after a new one was saved.
      editor:keys('yp<C-s>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      editor:sees_no('not saved')
      equal(at(editor), { 4, 3, 2, 'f' })
      -- The same when the statement runs again.
      sql("update narrow set name = 'another long name that comes from somewhere' where id = 1")
      editor:keys('<C-w>k<CR>')
      editor:sees('another long name')
      editor:keys('<C-w>j')
      editor:sees('· email')
      equal(at(editor), { 4, 3, 2, 'f' })
    end,
  },
  {
    'more rows keep the column too',
    function()
      sql('drop table if exists numbers')
      sql("create table numbers as select g as id, 'n'::text as name, 'abc'::text as email from generate_series(1, 6000) g")
      sql('alter table numbers add primary key (id)')
      local editor = rows_of('select id, case when id = 5900 then repeat(name, 30) else name end as name, email from numbers order by id')
      editor:keys('5G<Tab><Tab>ll')
      editor:sees('row 5 · email')
      editor:keys('M')
      editor:sees('6,000 rows')
      editor:keys('5900G')
      editor:sees('nnnnnnnnnn')
      editor:sees('row 5,900 · email')
      equal(editor:lua([[
        local place = require('querent.results').place()
        return { place.row, place.column, place.letters }
      ]]), { 5900, 3, 2 })
      editor:keys('5G')
      editor:sees('row 5 · email')
    end,
  },
  {
    'several lines for one value say what else is possible',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>\27[200~x\ry\rz\r\27[201~')
      editor:sees('Select 3 rows to give each its own line')
      equal(value_of(editor, 1, 2), 'x\ny\nz')
      editor:keys('u')
      editor:sees_no('not saved')
      editor:keys('gg0<Tab>Vj\27[200~a\tb\rc\td\r\27[201~')
      editor:sees('Copy one column at a time')
      editor:answers('<CR>')
      editor:sees_no('Copy one column')
      equal(changes(editor), 0)
      -- Few changes that differ need no summary.
      editor:keys('gg0<Tab>sone<CR>jstwo<CR>jsthree<CR>')
      editor:sees('3 changed')
      editor:keys(':w<CR>')
      editor:sees('Save on shop')
      equal(editor:screen():find("name: 'one'", 1, true), nil)
      editor:answers('<CR>')
      editor:sees_no('Save on shop')
      editor:keys('gg0<Tab>stwo<CR>:w<CR>')
      editor:sees("name: 'two' in 2 rows, 'three' in 1 row")
    end,
  },
  {
    'each window on a result keeps its own row and a key belongs to the one where it is pressed',
    function()
      --- The rows and columns of all windows with rows, from the first one on, and which has the cursor.
      local function places(editor)
        return editor:lua([[
          local results, found, here = require('querent.results'), {}, nil
          local cursor = vim.api.nvim_get_current_win()
          for _, window in ipairs(vim.api.nvim_list_wins()) do
            local tab = results.tab_of(vim.api.nvim_win_get_buf(window))
            if tab and vim.api.nvim_win_get_config(window).relative == '' then
              table.insert(found, vim.api.nvim_win_get_cursor(window)[1] - 2)
              here = window == cursor and #found or here
            end
          end
          return { found, here }
        ]])
      end
      local function deleted(editor)
        return editor:lua([[
          local tab = require('querent.buffers').current_session().current
          local rows = vim.tbl_keys(tab.edits and tab.edits.deleted or {})
          table.sort(rows)
          return rows
        ]])
      end
      for _, split in ipairs({ '<C-w>s', '<C-w>v', ':tab split<CR>' }) do
        for _, is_first in ipairs({ true, false }) do
          people()
          local editor = rows_of(PEOPLE, { height = 44, width = 150 })
          editor:keys('j')
          editor:sees('row 2 · ')
          editor:keys(split)
          editor:until_true([[return #vim.fn.win_findbuf(vim.api.nvim_get_current_buf()) == 2]])
          if not is_first then
            editor:keys(split:find('tab') and 'gt' or '<C-w>w')
            if not split:find('tab') then
              editor:lua([[
                local wins = vim.fn.win_findbuf(require('querent.buffers').current_session().current.buffer)
                vim.api.nvim_set_current_win(math.max(unpack(wins)))
              ]])
            end
          end
          local what = split .. tostring(is_first)
          editor:keys('jj')
          editor:until_true([[return vim.api.nvim_win_get_cursor(0)[1] == 6]])
          local before = places(editor)
          equal({ before[1][before[2]], before[1][3 - before[2]] }, { 4, 2 }, what)
          editor:keys('dd')
          editor:sees('1 deleted')
          equal(deleted(editor), { 4 }, what)
          editor:keys('u')
          editor:sees_no('not saved')
          editor:keys('<Tab>sNew<CR>')
          editor:sees('*New')
          equal(value_of(editor, 4, 2), 'New', what)
          editor:keys('uyc')
          editor:sees('the value copied')
          equal(editor:lua('return _G.copied'), 'Cy', what)
          editor:keys('kp')
          editor:sees('1 changed')
          equal(value_of(editor, 3, 2), 'Cy', what)
          editor:keys('uVjgn')
          editor:sees('2 changed')
          equal({ value_of(editor, 3, 2), value_of(editor, 4, 2), value_of(editor, 2, 2) }, { vim.NIL, vim.NIL, vim.NIL }, what)
          editor:keys('u')
          editor:sees_no('not saved')
          equal(places(editor), { before[2] == 1 and { places(editor)[1][1], 2 } or { 2, places(editor)[1][2] }, before[2] }, what)
          -- A new row moves only this one.
          editor:keys('yp')
          editor:sees('1 new')
          local now = places(editor)[1]
          equal({ now[before[2]], now[3 - before[2]] }, { 5, 2 }, what)
          editor:keys('U')
          editor:sees_no('not saved')
          world.close_all()
        end
      end
    end,
  },
  {
    'two windows on a result keep their rows when it is saved and read again',
    function()
      local function rows_shown(editor)
        return editor:lua([[
          local results, found = require('querent.results'), {}
          for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
            local tab = results.tab_of(vim.api.nvim_win_get_buf(window))
            if tab and vim.api.nvim_win_get_config(window).relative == '' then
              local row = vim.api.nvim_win_get_cursor(window)[1] - 2
              table.insert(found, (results.cells(tab, row) or {})[1] or 'not read yet')
            end
          end
          return found
        ]])
      end
      --- The windows go back to their rows a moment after these have come. `false` means any row.
      local function shows(editor, wanted)
        vim.wait(20000, function()
          local found = rows_shown(editor)
          return #found == #wanted
            and vim.iter(ipairs(wanted)):all(function(index, row)
              return not row or found[index] == row
            end)
        end, 50)
        local found = rows_shown(editor)
        for index, row in ipairs(wanted) do
          wanted[index] = row or found[index]
        end
        equal(found, wanted)
      end
      people()
      local editor = rows_of('select p.*, 1 as one from p order by name', { height = 44, width = 110 })
      -- Ada, Bo, Cy, Eva: the upper one on Eva, the lower one on Bo.
      editor:keys('<C-w>s4G')
      editor:sees('row 4 · ')
      editor:keys('<C-w>j2G')
      editor:sees('row 2 · ')
      shows(editor, { '2', '3' })
      -- Bo goes to the end, and the statement runs again by itself.
      editor:keys('<Tab>sZoe<CR>:w<CR>')
      editor:sees('Save on shop')
      editor:answers('y')
      editor:sees('1 row saved')
      editor:is_done()
      editor:until_true([[return require('querent.results').cells(require('querent.buffers').current_session().current, 4)[2] == 'Zoe'
        and #vim.fn.win_findbuf(vim.api.nvim_get_current_buf()) == 2]])
      shows(editor, { '2', '3' })
      editor:keys('dd')
      editor:sees('1 deleted')
      editor:keys(':w<CR>')
      editor:sees("where id = 3")
      editor:answers('<CR>')
      editor:sees_no('Save on')
      editor:keys('u<C-w>k')
      editor:sees_no('not saved')
      editor:keys('dd:w<CR>')
      editor:sees('where id = 2')
      editor:answers('y')
      editor:sees('1 row saved')
      editor:is_done()
      shows(editor, { false, '3' })
      -- The statement runs again from the file.
      sql("insert into p values (0, 'Aaa', null)")
      editor:lua([[vim.api.nvim_set_current_win(vim.fn.bufwinid(require('querent.buffers').tabs()[1]))]])
      editor:keys('<CR>')
      editor:sees('Aaa')
      editor:is_done()
      shows(editor, { false, '3' })
      -- And all changes are taken back.
      editor:lua([[
        local wins = vim.fn.win_findbuf(require('querent.buffers').current_session().current.buffer)
        vim.api.nvim_set_current_win(math.max(unpack(wins)))
      ]])
      editor:keys('gn')
      editor:sees('1 changed')
      local before = rows_shown(editor)
      editor:keys(':e!<CR>')
      editor:sees('Take back')
      editor:answers('y')
      editor:sees_no('not saved')
      shows(editor, before)
      world.close_all()

      -- More rows.
      sql('drop table if exists many')
      sql('create table many as select g as id, null::text as name from generate_series(1, 6000) g')
      sql('alter table many add primary key (id)')
      editor = rows_of('select * from many order by id', { height = 44 })
      editor:keys('<C-w>s300G<C-w>j20G')
      editor:sees('row 20 · ')
      editor:keys('M')
      editor:sees('6,000 rows')
      editor:is_done()
      shows(editor, { '300', '20' })
      editor:keys('5900G')
      editor:sees('row 5,900 · ')
      -- These rows are read only now.
      editor:sees(' 5900 │')
      shows(editor, { '300', '5900' })
    end,
  },
}
