--- Running statements, errors, transactions and production.
local world = require('world')
local equal = world.equal

--- A Neovim with some SQL that has a connection.
local function with(connection, text, options)
  local name = ('run%d.sql'):format(vim.uv.hrtime() % 1000000)
  local file = world.file(name, text)
  local editor = world.editor(vim.tbl_extend('keep', options or {}, { file = file }))
  editor:command('Querent connect ' .. connection)
  editor:sees(name .. (connection == 'live' and ' !' or ' ') .. connection)
  return editor, name
end

local function name_of_first()
  return vim.trim(world.querent('run', 'shop', 'select name from customers where id = 1'))
end

return {
  {
    'enter runs only the statement under the cursor',
    function()
      local editor = with('shop', 'select 1 as one;\nselect name,\n  email\nfrom customers;\nselect 3 as three;\n')
      editor:keys('3G<CR>')
      editor:sees('Grace')
      editor:sees('3 rows')
      equal(editor:screen():find('three\n', 1, true), nil)
    end,
  },
  {
    'a selection and a file run one after the other up to the first error',
    function()
      local editor = with('shop', 'select 11 as a;\nselect 22 as b;\nselect 33 as c;\nselect nothing;\nselect 55 as e;\n')
      editor:keys('Vj<CR>')
      editor:sees('statement 2 of 2')
      editor:keys('g<CR>')
      editor:sees('statement 4 of 5')
      editor:sees('column "nothing" does not exist')
      equal(editor:lua([[
        local number = 0
        for _, tab in ipairs(require('querent.buffers').current_session().tabs) do number = number + 1 end
        return number
      ]]), 6)
    end,
  },
  {
    'an error is shown at its place',
    function()
      local editor = with('shop', '-- first\nselect 1;\nselect *\nfrom customers\nwhere nam = \'Ada\';\n')
      editor:keys('4G<CR>')
      editor:sees('Enter goes to line 5')
      editor:keys('<C-w>j')
      editor:keys('<CR>')
      editor:until_true([[return vim.deep_equal(vim.api.nvim_win_get_cursor(0), { 5, 6 })]])
    end,
  },
  {
    'a statement that takes long shows its time and can be cancelled',
    function()
      local editor = with('shop', 'select pg_sleep(60);\n')
      editor:keys('<CR>')
      editor:sees('Ctrl-C cancels')
      editor:keys('ix')
      editor:sees('xselect')
      editor:keys('<Esc>')
      vim.wait(100)
      editor:keys('<C-c>')
      editor:sees('cancelled')
      editor:sees_no('running')
    end,
  },
  {
    'a transaction lasts between statements and is visible until it ends',
    function()
      local editor = with('shop', 'begin;\nupdate customers set name = \'Eve\' where id = 1;\nselect name from customers where id = 1;\n')
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:sees('Eve')
      equal(name_of_first():find('Ada') ~= nil, true)
      editor:command('Querent rollback')
      editor:sees('the changes are undone')
      editor:sees_no('transaction open')
    end,
  },
  {
    'leaving with an open transaction asks and enter stays',
    function()
      local editor = with('shop', 'begin;\nupdate customers set name = \'Eve\' where id = 1;\n')
      editor:keys('g<CR>')
      editor:sees('transaction open')
      for _, how in ipairs({ 'qa', 'q', 'wqa' }) do
        editor:command(how)
        editor:sees('Stay here')
        editor:answers('<CR>')
        editor:sees_no('Stay here')
        editor:sees('transaction open')
      end
      editor:command('qa')
      editor:sees('Stay here')
      editor:answers('r')
      assert(editor:has_ended())
      equal(name_of_first():find('Ada') ~= nil, true)
    end,
  },
  {
    'another connection asks what becomes of an open transaction',
    function()
      local editor = with('shop', 'begin;\nupdate customers set email = \'new\' where id = 2;\n')
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:command('Querent connect reports')
      editor:sees('has an open transaction on shop')
      editor:answers('c')
      editor:sees(' reports ')
      local answer = world.querent('run', 'shop', 'select email from customers where id = 2')
      assert(answer:find('new'), answer)
      world.querent('run', 'shop', 'update customers set email = \'\' where id = 2')
    end,
  },
  {
    'a deleted buffer gives its open transaction back',
    function()
      local editor, name = with('shop', 'begin;\nselect 1;\n')
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:command('bdelete')
      editor:sees('still has an open transaction')
      editor:command('edit ' .. world.folder .. '/files/' .. name)
      editor:sees('transaction open')
    end,
  },
  {
    'production asks before a write and enter means no',
    function()
      local editor = with('live', 'select 1;\nupdate customers set name = \'Eve\' where id = 1;\n')
      editor:keys('<CR>')
      editor:sees('1 row')
      editor:keys('2G<CR>')
      editor:sees('PRODUCTION: live')
      editor:sees('  update customers set name = \'Eve\' where id = 1')
      editor:answers('<CR>')
      editor:sees('nothing was run')
      equal(name_of_first():find('Ada') ~= nil, true)
      -- What was typed before anybody could read the question is no answer.
      editor:keys('2G<CR>y')
      editor:sees('PRODUCTION: live')
      vim.wait(500)
      equal(name_of_first():find('Ada') ~= nil, true)
      editor:answers('y')
      editor:sees('1 row changed')
      equal(name_of_first():find('Eve') ~= nil, true)
      world.querent('run', 'shop', 'update customers set name = \'Ada\' where id = 1')
    end,
  },
  {
    'no function runs a statement without the question',
    function()
      local editor = with('live', 'delete from orders;\n')
      equal(editor:lua([[return require('querent.session').take_execute() == nil]]), true)
      editor:lua([[
        local run = require('querent.run')
        local session = require('querent.buffers').current_session()
        require('querent.async').go(run.run, session, { { text = 'delete from orders', class = 'write' } }, { confirmed = true })
      ]])
      editor:sees('PRODUCTION: live')
      -- Not even when it lies about what the statement does: the engine looks for itself.
      editor:answers('<Esc>')
      editor:sees_no('PRODUCTION: live')
      editor:lua([[
        local run = require('querent.run')
        local session = require('querent.buffers').current_session()
        require('querent.async').go(run.run, session, { { text = 'delete from orders', class = 'read' } }, {})
      ]])
      editor:sees('PRODUCTION: live')
      editor:answers('<Esc>')
      assert(world.querent('run', 'shop', 'select count(*) from orders'):find('120'))
    end,
  },
  {
    'after the engine has ended the text on the screen is what runs',
    function()
      local editor = with('shop', 'select 1 as a;\n')
      editor:keys('<CR>')
      editor:sees('1 row')
      world.querent('stop')
      editor:until_true([[return not require('querent.client').is_running()]])
      -- An edit without a language server makes Neovim lose track of the buffer.
      editor:keys('ccselect 2 as b;<Esc>')
      editor:sees('select 2 as b')
      vim.wait(300)
      for _, text in ipairs({ 'select 2 as b', 'select 3 as c', 'select 4 as d' }) do
        editor:keys('cc' .. text .. ';<Esc>')
        editor:sees(text .. ';')
        vim.wait(100)
        editor:keys('<CR>')
        editor:until_true(
          [[local tab = require('querent.buffers').current_session().current return tab ~= nil and tab.sql == ...]],
          text
        )
      end
    end,
  },
  {
    'a buffer that gets its name later keeps its connection and its transaction',
    function()
      local editor = world.editor()
      editor:command('Querent connect shop')
      editor:sees('no name shop')
      editor:keys('ibegin;<Esc><CR>')
      editor:sees('transaction open')
      editor:command('write ' .. world.folder .. '/files/later.sql')
      editor:sees('later.sql shop')
      editor:sees('transaction open')
      editor:keys('ccselect 5 as five;<Esc>')
      vim.wait(100)
      editor:keys('<CR>')
      editor:sees(' five')
      editor:sees('1 row')
    end,
  },
}
