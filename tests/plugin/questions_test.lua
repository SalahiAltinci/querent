--- Questions: what they show, and what counts as an answer.
local world = require('world')
local equal = world.equal

return {
  {
    'typing on answers no question',
    function()
      world.fill()
      local editor = world.with('live', 'delete from t where id > 0;\n')
      editor:keys('<CR>')
      editor:sees('PRODUCTION: live')
      for letter in ('osort by id y'):gmatch('.') do
        editor:keys(letter)
        vim.wait(60)
      end
      vim.wait(200)
      equal(world.count(), 10)
      editor:sees('PRODUCTION: live')
      equal(editor:lua('return #vim.api.nvim_list_wins() > 1'), true)
      editor:answers('y')
      editor:sees('10 rows changed')
      equal(world.count(), 0)
    end,
  },
  {
    'n and q mean no in every question',
    function()
      world.fill()
      local editor = world.with('live', 'delete from t where id > 0;\nbegin;\n')
      for _, key in ipairs({ 'n', 'q', '<Esc>' }) do
        editor:keys('1G<CR>')
        editor:sees('PRODUCTION: live')
        editor:answers(key)
        editor:sees_no('PRODUCTION: live')
      end
      equal(world.count(), 10)
      editor:keys('2G<CR>')
      editor:sees('transaction open')
      editor:is_done()
      for _, key in ipairs({ 'n', 'q' }) do
        editor:command('qa')
        editor:sees('Leave Neovim')
        editor:answers(key)
        editor:sees_no('Leave Neovim')
      end
      editor:sees('transaction open')
    end,
  },
  {
    'a long statement scrolls above the choices',
    function()
      world.fill()
      local lines = { 'delete from t where id in (' }
      for number = 1, 60 do
        table.insert(lines, ('  %d,'):format(number + 100))
      end
      table.insert(lines, '  1);')
      local editor = world.with('live', table.concat(lines, '\n') .. '\n', { height = 24 })
      editor:keys('<CR>')
      editor:sees('delete from t where id in (')
      editor:sees('Yes, run it on live')
      editor:sees('No, don\'t run it')
      editor:keys('G')
      editor:sees('    1)')
      editor:sees('Yes, run it on live')
      editor:answers('y')
      editor:sees('1 row changed')
    end,
  },
  {
    'the question for a file shows each statement that writes',
    function()
      world.fill()
      local editor = world.with(
        'live',
        'insert into t values (77);\nselect 1;\ndelete from t where id = 5;\ndelete from t;\n'
      )
      editor:keys('g<CR>')
      editor:sees('These 3 statements may change')
      editor:sees('insert into t values (77)')
      editor:sees('delete from t where id = 5')
      editor:sees('1 of them have no `where`')
      editor:sees('^ every row')
      editor:answers('<CR>')
      equal(world.count(), 10)
    end,
  },
  {
    'a change of every row asks on every connection',
    function()
      world.fill()
      local editor = world.with(
        'shop',
        'with gone as (\n  delete from t /* where id = 1 */ returning id)\nselect count(*) from gone;\ndelete from t where id = 1;\n'
      )
      editor:keys('<CR>')
      editor:sees('it changes every row')
      editor:answers('<CR>')
      editor:sees('nothing was run')
      equal(world.count(), 10)
      editor:keys('G<CR>')
      editor:sees('1 row changed')
      equal(world.count(), 9)
      editor:keys('gg<CR>')
      editor:sees('it changes every row')
      editor:answers('y')
      editor:sees_no('it changes every row')
      editor:is_done()
      equal(world.count(), 0)
      world.close_all()
      local other = world.with('shop', 'delete from t;\n', { setup = { ask_without_where = false } })
      other:keys('<CR>')
      other:sees('0 rows changed')
    end,
  },
  {
    'a click on a choice answers and one beside it does not',
    function()
      world.fill()
      local editor = world.with('live', 'delete from t where id = 1;\n', { before = 'vim.o.mouse = "a"' })
      editor:keys('<CR>')
      editor:sees('PRODUCTION: live')
      vim.wait(400)
      editor:click('This statement may')
      vim.wait(400)
      editor:sees('PRODUCTION: live')
      editor:click('Yes, run it')
      editor:sees('1 row changed')
      equal(world.count(), 9)
    end,
  },
  {
    'closing a tab asks about a write that still runs',
    function()
      local editor = world.with('shop', 'create table slowly as select pg_sleep(20) is null as done;\n')
      editor:keys('<CR>')
      editor:sees('running')
      editor:keys('gX')
      editor:sees('may change data is still running')
      editor:answers('<CR>')
      editor:sees_no('may change data is still running')
      editor:keys('gX')
      editor:sees('may change data is still running')
      editor:answers('c')
      editor:until_true([[return #require('querent.buffers').tabs() == 0]])
    end,
  },
  {
    'leaving asks with the option confirm too',
    function()
      local editor = world.with('shop', 'begin;\n', { before = 'vim.o.confirm = true' })
      editor:keys('<CR>')
      editor:sees('transaction open')
      editor:is_done()
      editor:command('qa')
      editor:sees('Leave Neovim')
      editor:answers('n')
      editor:sees_no('Leave Neovim')
      editor:sees('transaction open')
      equal(editor:lua('return vim.o.confirm'), true)
    end,
  },
  {
    'truncate asks as a delete of every row does',
    function()
      world.fill()
      local editor = world.with('shop', 'truncate t;\nexplain analyse delete from t;\ncreate table other_one (id int);\ndrop table other_one;\n')
      editor:keys('<CR>')
      editor:sees('It deletes every row')
      editor:answers('n')
      editor:sees('nothing was run')
      editor:keys('2G<CR>')
      editor:sees('it changes every row')
      editor:answers('n')
      equal(world.count(), 10)
      -- Not here, because nobody drops a table without meaning it.
      editor:keys('3GVj<CR>')
      editor:sees('statement 2 of 2')
    end,
  },
  {
    'an agreement is good for one statement and one time',
    function()
      world.fill()
      local editor = world.with('live', 'delete from t where id = 1;\n')
      editor:lua([[
        local client = require('querent.client')
        local send = client.send
        client.send = function(method, params, ...)
          if method == 'querent/run' then _G.stolen = params end
          return send(method, params, ...)
        end
      ]])
      editor:keys('<CR>')
      editor:sees('PRODUCTION: live')
      editor:answers('y')
      editor:sees('1 row changed')
      editor:lua([[
        local its = vim.lsp.get_clients({ name = 'querent' })[1]
        _G.codes = {}
        local function note(err) table.insert(_G.codes, err and err.code or 'worked') end
        its:request('querent/run', _G.stolen, note)
        _G.stolen.sql = 'delete from t where id < 9'
        its:request('querent/run', _G.stolen, note)
      ]])
      editor:until_true('return #_G.codes == 2')
      equal(editor:lua('return _G.codes'), { -32004, -32004 })
      equal(world.count(), 9)
    end,
  },
}
