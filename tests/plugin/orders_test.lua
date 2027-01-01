--- What runs is what the screen says at the moment of the key: this text, on this connection.
local world = require('world')
local equal = world.equal

return {
  {
    'an edit without connection and engine runs as it is on the screen',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t;\n')
      -- On its way there it would start the engine again.
      editor:until_true('return #vim.lsp.get_clients({ bufnr = 0 }) > 0')
      editor:command('Querent disconnect')
      editor:sees('no connection')
      world.querent('stop')
      editor:until_true([[return not require('querent.client').is_running()]])
      editor:keys('$x')
      editor:command('Querent connect shop')
      editor:until_true([[return vim.b.querent == 'shop']])
      editor:keys('A where id = 1<Esc>')
      editor:sees('t where id = 1')
      editor:keys('<CR>')
      editor:sees('1 row changed')
      equal(world.count(), 9)
    end,
  },
  {
    'a session that opens too late is not used by another connection',
    function()
      local other = world.other_database('b')
      world.add_connection('slow', nil, { port = world.slow_port(900) })
      world.add_connection('other', nil, { database = other })
      local editor = world.with('slow', 'select current_database();\n')
      editor:keys('<CR>')
      editor:sees('running')
      editor:command('Querent connect other')
      editor:sees(' other ')
      editor:sees('has another connection now, so nothing was run')
      vim.wait(900)
      editor:keys('<CR>')
      editor:sees(other)
      equal(editor:result().connection, 'other')
    end,
  },
  {
    'cancelling while it connects runs nothing',
    function()
      world.fill()
      world.add_connection('slow2', nil, { port = world.slow_port(700) })
      local editor = world.with('slow2', 'delete from t where id > 0;\n')
      editor:keys('<CR>')
      editor:sees('running')
      editor:keys('<C-c>')
      editor:sees('cancelled')
      editor:is_done()
      vim.wait(1000)
      equal(world.count(), 10)
    end,
  },
  {
    'the rest of a file does not run in the connection that comes next',
    function()
      local other = world.other_database('c')
      world.add_connection('next', nil, { database = other })
      local lines = {}
      for number = 1, 300 do
        lines[number] = ('select %d, pg_sleep(0.01);'):format(number)
      end
      local editor = world.with('shop', table.concat(lines, '\n') .. '\n')
      editor:keys('g<CR>')
      editor:sees('statement 3 of')
      editor:command('Querent connect next')
      editor:sees('has another connection now, so the last')
      editor:sees(' next ')
      editor:is_done()
      equal(editor:result().connection, 'shop')
    end,
  },
  {
    'switching asks first when a write of the file is still to come',
    function()
      local editor = world.with('shop', 'select pg_sleep(1.5);\ncreate table landed (id int);\n')
      editor:keys('g<CR>')
      editor:sees('running')
      editor:command('Querent connect reports')
      editor:sees('may change data is still running')
      editor:answers('c')
      editor:sees(' reports ')
      equal((pcall(world.querent, 'run', 'shop', 'select * from landed')), false)
    end,
  },
  {
    'more rows come only from the connection of the result',
    function()
      world.add_connection('other5', nil, { database = world.other_database('d') })
      local editor = world.with('live', 'select g, current_database() from generate_series(1, 6000) g;\n')
      editor:keys('<CR>')
      editor:sees('first 5,000 rows')
      editor:command('Querent connect other5')
      editor:sees(' other5 ')
      editor:keys('<C-w>j')
      editor:keys('M')
      editor:sees('these rows are from live, but the file has the connection other5')
      equal(editor:result().connection, 'live')
    end,
  },
  {
    'a changed connection is used from the next statement on',
    function()
      local other = world.other_database('e')
      world.add_connection('moved')
      local editor = world.with('moved', 'select current_database();\nbegin;\nselect g from generate_series(1, 6000) g;\n')
      editor:keys('<CR>')
      editor:sees(world.database)
      editor:is_done()
      world.edit_connection('moved', 'production = true', { database = other })
      editor:keys('<CR>')
      editor:sees('the connection was changed')
      editor:sees(other)
      editor:sees('PRODUCTION moved')
      -- With an open transaction the user has to decide.
      editor:keys('2G<CR>')
      editor:sees('transaction open')
      editor:is_done()
      world.edit_connection('moved')
      editor:keys('1G<CR>')
      editor:sees('Somebody has changed the connection moved')
      editor:answers('n')
      editor:sees('nothing was run')
      editor:sees('transaction open')
      editor:keys('<CR>')
      editor:sees('Somebody has changed the connection moved')
      editor:answers('r')
      editor:sees_no('transaction open')
      editor:sees('the connection was changed')
      equal(editor:result().row[1], world.database)
      -- Rows from before the change don't get more from after it.
      editor:keys('3G<CR>')
      editor:sees('first 5,000 rows')
      world.edit_connection('moved', nil, { database = other })
      editor:keys('<C-w>j')
      editor:keys('M')
      editor:sees('has been changed since')
    end,
  },
  {
    'nothing but the question can agree to a write on production',
    function()
      world.fill()
      local editor = world.with('live', 'select 1;\n')
      editor:lua([[
        _G.codes = {}
        local client = require('querent.client')
        local function note(err) table.insert(_G.codes, err and err.code or 'worked') end
        equal = client.take_confirm() == nil and require('querent.session').take_execute() == nil
        require('querent.async').go(function()
          local session = client.request('querent/open', { connection = 'live' }).session
          local function params(id)
            return { session = session, sql = 'delete from t where id = ' .. id, confirmed = true }
          end
          local _, err = client.request('querent/run', params(1))
          note(err)
          local of_neovim = vim.lsp.get_clients({ name = 'querent' })[1]
          of_neovim:request('querent/run', params(2), note)
          of_neovim.rpc.request('querent/run', params(3), note)
          of_neovim.rpc.notify('querent/run', params(4))
          of_neovim:notify('querent/run', params(5))
        end)
      ]])
      editor:until_true('return #_G.codes == 3')
      equal(editor:lua('return _G.codes'), { -32004, -32004, -32004 })
      equal(editor:lua('return equal'), true)
      equal(world.count(), 10)
      -- Running it in the ordinary way asks, whatever the caller says about it.
      editor:lua([[
        local session = require('querent.buffers').current_session()
        require('querent.float').ask = function(_, done) done(true) end
        require('querent.async').go(require('querent.run').run, session, { text = 'delete from t' }, { confirmed = true })
      ]])
      editor:sees('PRODUCTION: live')
      editor:answers('<CR>')
      editor:sees('nothing was run')
      equal(world.count(), 10)
    end,
  },
  {
    'a block runs exactly what is marked',
    function()
      world.fill()
      local editor = world.with('shop', 'delete from t where id = 1; delete from t;\nselect 1;\n')
      editor:keys('0<C-v>25l<CR>')
      editor:sees('1 row changed')
      equal(world.count(), 9)
      -- Two columns of a text, of which the second is no SQL.
      editor:keys('ggdGiselect 7    nonsense<CR> as seven  too<Esc>')
      editor:keys('gg0<C-v>j8l<CR>')
      editor:sees(' seven')
    end,
  },
  {
    'keys that wait behind enter do not change what a selection runs',
    function()
      local lines = { 'select 1 as one;', 'select 2 as two;', 'select 3 as three;', 'select 4 as four;' }
      for _, keys in ipairs({ 'ggVj<CR>', 'ggvj$<CR>', 'gg<C-v>j$<CR>' }) do
        local editor = world.with('shop', table.concat(lines, '\n') .. '\n')
        -- All at once, as when Neovim was busy for a moment. The last ones delete the first line.
        editor:keys(keys .. 'ggdd')
        editor:sees(' two ')
        editor:is_done()
        equal(editor:result().sql, 'select 2 as two', keys)
        equal(editor:lua('return vim.api.nvim_buf_get_lines(0, 0, -1, false)'), vim.list_slice(lines, 2), keys)
        world.close_all()
      end
    end,
  },
  {
    'only the end of a selection is a part of it',
    function()
      local editor = world.with('shop', 'select \'é\' as "ä"; select 2 as two;\n')
      editor:keys('0vf;<CR>')
      editor:sees(' ä ')
      equal(editor:result().sql, 'select \'é\' as "ä"')
    end,
  },
  {
    'a name and enter that arrive together choose that name',
    function()
      local editor = world.with('shop', 'select 1;\n')
      -- Without waiting for the list, which would otherwise be the file.
      editor:keys('gsrepo<CR>')
      editor:sees(' reports ')
      equal(editor:lua('return vim.api.nvim_buf_get_lines(0, 0, -1, false)'), { 'select 1;' })
      editor:keys('gs')
      editor:sees('Connection for')
      editor:keys('nothing<CR>')
      editor:sees('Nothing has this name')
      editor:keys('<C-u>')
      editor:keys('<Esc>')
      editor:sees_no('Connection for')
      equal(editor:lua('return vim.b.querent'), 'reports')
    end,
  },
  {
    'a file with mixed line ends runs',
    function()
      local editor = world.with('shop', 'select 1 as one,\r\n  2 as two;\nselect 3 as three;\r\n')
      editor:keys('G<CR>')
      editor:sees('row 1 · three')
      editor:is_done()
      editor:keys('gg<CR>')
      editor:sees(' one │ two')
    end,
  },
}
