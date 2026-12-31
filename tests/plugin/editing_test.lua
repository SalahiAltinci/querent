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

local BEFORE = '1\tAda\ta\n2\tEva\t\\N\n3\tBo\t\n4\tCy\td'
local PEOPLE = 'select * from p order by id'

return {
  {
    'changed and new and deleted rows have marks and one save writes them all',
    function()
      people()
      local editor = rows_of(PEOPLE)
      editor:keys('<Tab>aline<CR>')
      editor:sees('~ 1 │*Adaline │ a')
      editor:sees('1 changed, not saved')
      editor:keys('j<Tab>ix<CR>')
      editor:sees('~ 2 │ Eva     │*x')
      editor:keys('jgn')
      editor:sees('~ 3 │ Bo      │*<null>')
      editor:keys('jdd')
      editor:sees('× 4 │ Cy')
      -- Typed at once, as somebody does who knows the keys.
      editor:keys('oi9<Tab>dd<Tab>new<CR>')
      editor:sees('+       9 │ dd')
      editor:sees('3 changed, 1 new, 1 deleted, not saved')
      editor:sees(' +')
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
      editor:keys('<Tab>aX<CR>')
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
      editor:keys('uugg0<Tab>a<BS><CR>')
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
      editor:keys('i')
      editor:sees('marked as deleted')
      editor:keys('dd')
      editor:sees_no('1 deleted')
      editor:keys('o')
      editor:sees('+<needed>')
      editor:keys('dd')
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
      -- `Enter` makes a line in the window that shows a value in full.
      editor:keys('<Tab><CR>')
      editor:sees('i changes it')
      editor:keys('a<CR>!<Esc>')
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
      editor:sees('~ 2 │ Eva  │*null')
      -- Opening a null and leaving it again changes nothing.
      editor:keys('ui<Esc><Esc>')
      editor:sees_no('not saved')
      -- An empty text in place of the null.
      editor:keys('ix<BS><CR>')
      editor:sees('1 changed')
      editor:keys('<S-Tab><S-Tab>a<C-u><CR>')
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
      editor:keys('dd')
      editor:sees('not add or delete rows')
      editor:keys('<Tab><Tab>a<C-u>8<CR>')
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
      editor:keys('<Tab>aX<CR>')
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
      editor:keys('<Tab>aX<CR><C-w>k')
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
        editor:keys('<Tab>aX<CR>')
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
      editor:keys('o')
      editor:sees('+<needed>')
      editor:keys(':w<CR>')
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
      editor:keys('<Tab>aX<CR>')
      editor:sees('*AdaX')
      editor:keys('yy')
      editor:sees('without the changes that aren\'t saved')
      equal(editor:lua('return _G.copied'), '1,Ada,a\n')
      editor:keys('yc')
      editor:sees('the value copied')
      equal(editor:lua('return _G.copied'), 'AdaX')
      editor:keys('oyy')
      editor:sees('isn\'t in the database yet')
    end,
  },
}
