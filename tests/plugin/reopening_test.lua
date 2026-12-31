--- The files of the last time, closed files, more than one console, and the way to a table.
local world = require('world')
local equal = world.equal

--- Opens files with some lines, each with the cursor somewhere else.
local function open_files(editor, prefix, connections)
  for number, connection in ipairs(connections) do
    local path = world.file(('%s%d.sql'):format(prefix, number), ('select 1;\n'):rep(9))
    editor:command('edit ' .. path)
    editor:until_true('return vim.fn.expand("%:t") == ...', vim.fs.basename(path))
    editor:command('Querent connect ' .. connection)
    editor:until_true('return vim.b.querent == ...', connection)
    editor:type((number + 1) .. 'Gw')
  end
end

local function tabs(editor)
  return editor:lua([[
    local buffers, found = require('querent.buffers'), {}
    for _, buffer in ipairs(buffers.tabs()) do
      local name = vim.fs.basename(vim.api.nvim_buf_get_name(buffer))
      table.insert(found, name .. ' ' .. buffers.state[buffer].session.connection)
    end
    return found
  ]])
end

local function lists(home)
  local paths = vim.fn.glob(home .. '/open/*.json', true, true)
  return paths
end

--- As if its Neovim had ended some days before.
local function make_older(path, days)
  local list = vim.json.decode(table.concat(vim.fn.readfile(path)))
  list.at = list.at - days * 86400
  vim.fn.writefile({ vim.json.encode(list) }, path)
end

return {
  {
    'the files of yesterday come back in their order, with connections and cursors',
    function()
      local env, home = world.fresh_home()
      local editor = world.editor({ env = env })
      open_files(editor, 'day', { 'shop', 'live', 'reports' })
      editor:type('2gb')
      editor:sees('2 day2.sql !live ×')
      editor:command('qall')
      assert(editor:has_ended())
      equal(#lists(home), 1)
      equal(vim.uv.fs_stat(lists(home)[1]).mode % 512, tonumber('600', 8))
      make_older(lists(home)[1], 1)
      vim.fn.delete(world.folder .. '/files/day3.sql')

      local next_day = world.editor({ env = env })
      vim.wait(300)
      equal(tabs(next_day), {})
      next_day:command('Querent')
      next_day:sees('Enter reopens day1,')
      next_day:sees('day2')
      next_day:sees('yesterday')
      equal(tabs(next_day), {})
      next_day:type('<CR>')
      next_day:sees('2 day2')
      next_day:sees_no('reopens')
      equal(tabs(next_day), { 'day1.sql shop', 'day2.sql live' })
      equal(next_day:lua('return { vim.fn.expand("%:t"), vim.api.nvim_win_get_cursor(0) }'), { 'day2.sql', { 3, 7 } })
      next_day:type('H')
      next_day:until_true('return vim.fn.expand("%:t") == "day1.sql"')
      equal(next_day:lua('return vim.api.nvim_win_get_cursor(0)'), { 2, 7 })
    end,
  },
  {
    'two Neovims keep a list each, and one that was killed is offered too',
    function()
      local env, home = world.fresh_home()
      local first, second = world.editor({ env = env }), world.editor({ env = env })
      open_files(first, 'left', { 'shop', 'shop' })
      open_files(second, 'right', { 'live' })
      local deadline = vim.wait(5000, function()
        return #lists(home) == 2
      end, 20)
      assert(deadline, 'there are not two lists')
      -- The last file is there after a moment.
      vim.wait(600)
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      local third = world.editor({ env = env })
      third:command('Querent')
      third:sees('Enter reopens left1')
      third:sees_no('right1')
      second:command('qall')
      assert(second:has_ended())
      third:command('Querent')
      third:sees_no('reopens')
      third:command('Querent')
      third:sees('reopens right1')
      third:type('<CR>')
      third:sees('right1.sql')
      equal(tabs(third), { 'right1.sql live' })
      -- The other one is still there for the next.
      local fourth = world.editor({ env = env })
      fourth:command('Querent')
      fourth:sees('Enter reopens left1')
      fourth:sees_no('reopens right1')
    end,
  },
  {
    'a closed file is in the list of tabs and opens where the cursor was',
    function()
      local env = world.fresh_home()
      local editor = world.editor({ env = env })
      open_files(editor, 'closed', { 'shop', 'live' })
      editor:type('gX')
      editor:sees('1 closed1.sql shop ×')
      editor:type('gb')
      editor:sees('live  closed ')
      editor:type('closed2')
      editor:type('<CR>')
      editor:sees('2 closed2.sql !live ×')
      equal(editor:lua('return vim.api.nvim_win_get_cursor(0)'), { 3, 7 })
      -- A file whose connection was taken away on purpose isn't one of them.
      editor:command('Querent disconnect')
      editor:sees('no connection')
      equal(editor:lua('return #require("querent.reopen").closed()'), 0)
    end,
  },
  {
    'a connection can have several consoles with names',
    function()
      local env, home = world.fresh_home()
      local editor = world.editor({ env = env, width = 120 })
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:command('call search("shop PostgreSQL")')
      editor:type('C')
      editor:sees('Consoles of shop')
      editor:sees('+ New console 2')
      editor:type('clean up')
      editor:sees('+ New console clean-up')
      editor:type('<CR>')
      editor:sees('console clean-up')
      editor:type('iselect 1;<Esc>')
      local path = home .. '/consoles/more/shop/clean-up.sql'
      assert(vim.wait(5000, function()
        local found = vim.uv.fs_stat(path)
        return found ~= nil and found.mode % 512 == tonumber('600', 8)
      end, 20), 'the console is not saved, or others can read it')
      editor:command('Querent console shop')
      editor:until_true('return vim.fn.expand("%:t") == "shop.sql"')
      equal(tabs(editor), { 'clean-up.sql shop', 'shop.sql shop' })
      editor:type('H')
      editor:sees('1 console clean-up shop ×')
      editor:type('gX')
      editor:sees('1 console shop ×')
      editor:type('gb')
      editor:sees('console clean-up  shop  closed')
      editor:type('clean<CR>')
      editor:sees('2 console clean-up shop ×')
      -- An empty one goes away with its tab.
      editor:type('dd')
      editor:type('gX')
      editor:sees_no('clean-up')
      equal(vim.uv.fs_stat(path), nil)
    end,
  },
  {
    'a file that another Neovim has open is left out and nothing asks',
    function()
      local env = world.fresh_home()
      local options = { env = env, before = 'vim.o.directory = "' .. env.XDG_STATE_HOME .. '//"' }
      local first = world.editor(options)
      open_files(first, 'swap', { 'shop', 'shop' })
      first:command('qall')
      assert(first:has_ended())
      local second = world.editor(options)
      second:command('set swapfile')
      second:command('edit ' .. world.folder .. '/files/swap1.sql')
      second:type('x')
      second:until_true('return vim.fn.swapname("%") ~= ""')
      second:command('preserve')
      local third = world.editor(options)
      third:command('set swapfile')
      third:command('Querent')
      -- The second one has the file open with its connection, but not the other one.
      third:sees('Enter reopens swap1')
      third:type('<CR>')
      third:sees('swap1: open in another Neovim, so not here')
      equal(tabs(third), { 'swap2.sql shop' })
    end,
  },
  {
    'text that a crash has left is offered, and nothing of it gets lost before the file is saved',
    function()
      local env = world.fresh_home()
      local options = { env = env, before = 'vim.o.directory = "' .. env.XDG_STATE_HOME .. '//"' }
      local first = world.editor(options)
      first:command('set swapfile')
      open_files(first, 'crash', { 'shop', 'shop' })
      first:type('ggOselect 777;<Esc>')
      first:command('preserve')
      first:sees('File preserved')
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      local path = world.folder .. '/files/crash2.sql'
      local second = world.editor(options)
      second:command('Querent')
      second:sees('Enter reopens crash1')
      second:type('<CR>')
      second:sees('crash2.sql has text that wasn\'t saved')
      -- Later: it stays where one finds it.
      second:answers('<CR>')
      second:sees_no('wasn\'t saved')
      equal(tabs(second), { 'crash1.sql shop' })
      second:type('gb')
      second:sees('crash2.sql  shop  has unsaved text')
      second:type('crash2<CR>')
      second:sees('Restore it')
      second:answers('r')
      second:sees('select 777;')
      equal(tabs(second), { 'crash1.sql shop', 'crash2.sql shop' })
      equal(vim.fn.readfile(path)[1], 'select 1;')
      equal(second:lua('return #vim.fn.swapfilelist() > 0'), true)
      second:command('w')
      second:until_true('return not vim.bo.modified')
      equal(vim.fn.readfile(path)[1], 'select 777;')
      equal(second:lua('return #vim.iter(vim.fn.swapfilelist()):filter(function(f) return vim.fn.swapinfo(f).pid == 0 end):totable()'), 0)
    end,
  },
  {
    'a file comes back with the connection that it has now, or not at all without one',
    function()
      local env = world.fresh_home()
      local first = world.editor({ env = env })
      open_files(first, 'moved', { 'live', 'live', 'live' })
      first:command('qall')
      assert(first:has_ended())
      local second = world.editor({ env = env, file = world.folder .. '/files/moved1.sql' })
      second:until_true('return vim.b.querent == "live"')
      second:command('Querent connect shop')
      second:until_true('return vim.b.querent == "shop"')
      second:command('edit ' .. world.folder .. '/files/moved2.sql')
      second:until_true('return vim.b.querent == "live"')
      second:command('Querent disconnect')
      second:sees('no connection')
      second:command('qall!')
      assert(second:has_ended())
      local third = world.editor({ env = env })
      third:command('Querent')
      third:sees('reopens moved1')
      third:command('call search("moved3") | normal! 0')
      third:lua([[
        local reopen = require('querent.reopen')
        for _, offer in ipairs(reopen.offers()) do
          if #offer.files == 2 then reopen.open(offer) end
        end
      ]])
      third:until_true('return #require("querent.buffers").tabs() == 2')
      equal(tabs(third), { 'moved1.sql shop', 'moved3.sql live' })
    end,
  },
  {
    'a short visit to one file hides no larger list, and tabs closed one after the other come back',
    function()
      local env = world.fresh_home()
      local first = world.editor({ env = env })
      open_files(first, 'many', { 'shop', 'shop', 'shop' })
      for _ = 1, 2 do
        first:type(':q<CR>')
        vim.wait(300)
      end
      first:until_true('return #require("querent.buffers").tabs() == 1')
      first:type(':q<CR>')
      assert(first:has_ended())
      local file = world.file('visit.sql', 'select 1;\n')
      for _ = 1, 3 do
        local visit = world.editor({ env = env, file = file })
        visit:command('Querent connect shop')
        visit:until_true('return vim.b.querent == "shop"')
        visit:command('qall')
        assert(visit:has_ended())
      end
      local later = world.editor({ env = env, width = 160 })
      later:command('Querent')
      later:sees('Enter reopens visit')
      later:sees('Enter reopens many1, many2, many3')
      equal(#later:lua('return vim.tbl_map(function(o) return o.text end, require("querent.reopen").offers())'), 2)
      later:command('qall')
      -- Also when Neovim began with a file.
      local with_file = world.editor({ env = env, file = file, width = 160 })
      with_file:until_true('return vim.b.querent == "shop"')
      with_file:command('Querent')
      with_file:sees('Enter reopens many1, many2, many3')
      with_file:type('<CR>')
      with_file:until_true('return #require("querent.buffers").tabs() == 4')
    end,
  },
  {
    'a console keeps what is typed without leaving insert mode, and that of another Neovim',
    function()
      local env, home = world.fresh_home()
      local first = world.editor({ env = env })
      first:command('Querent console shop notes')
      first:sees('console notes')
      local second = world.editor({ env = env })
      second:command('Querent console shop notes')
      second:sees('console notes')
      second:type('iselect 12345;')
      local path = home .. '/consoles/more/shop/notes.sql'
      assert(vim.wait(5000, function()
        return vim.uv.fs_stat(path) ~= nil and vim.fn.readfile(path)[1] == 'select 12345;'
      end, 20), 'it is not saved while typing')
      equal(second:lua('return vim.api.nvim_get_mode().mode:sub(1, 1)'), 'i')
      -- The first one still has an empty buffer.
      first:type('gX')
      first:until_true('return #require("querent.buffers").tabs() == 0')
      equal(vim.fn.readfile(path), { 'select 12345;' })
    end,
  },
  {
    'consoles are below their connection, where they get another name or are deleted',
    function()
      local env, home = world.fresh_home()
      local editor = world.editor({ env = env, width = 120 })
      -- A name is no pattern.
      for _, name in ipairs({ 'abc', 'a*' }) do
        editor:command('Querent console shop ' .. name)
        editor:sees('console ' .. name)
        editor:type('iselect 1;<Esc>')
      end
      editor:command('Querent')
      editor:command('call search("shop PostgreSQL")')
      editor:type('<CR>')
      editor:sees('▾ consoles 3')
      equal(tabs(editor), { 'abc.sql shop', 'a*.sql shop' })
      editor:command('call search(" abc$")')
      editor:type('n')
      editor:sees('New name for the console abc: abc')
      editor:type('d<CR>')
      editor:sees('console abcd')
      equal(tabs(editor), { 'abcd.sql shop', 'a*.sql shop' })
      equal(vim.uv.fs_stat(home .. '/consoles/more/shop/abc.sql'), nil)
      editor:command('call search(" abcd$")')
      editor:type('D')
      editor:sees('Delete the console abcd of shop')
      editor:answers('y')
      editor:sees('▾ consoles 2')
      equal(vim.uv.fs_stat(home .. '/consoles/more/shop/abcd.sql'), nil)
      equal(tabs(editor), { 'a*.sql shop' })
    end,
  },
  {
    'a new name of a connection that differs only in its letters loses nothing',
    function()
      world.add_connection('mixed')
      local env, home = world.fresh_home()
      local editor = world.editor({ env = env })
      editor:command('Querent console mixed')
      editor:sees('console mixed')
      editor:type('iselect 5;<Esc><CR>')
      editor:sees('1 row,')
      editor:command('Querent rename mixed Mixed')
      editor:until_true('return vim.b.querent == "Mixed"')
      equal(editor:lua('return #require("querent.memory").records("history/Mixed")'), 1)
      equal(vim.fn.readfile(home .. '/consoles/Mixed.sql'), { 'select 5;' })
      editor:until_true('return require("querent.buffers").state[vim.api.nvim_get_current_buf()].problem == nil')
      equal(tabs(editor), { 'Mixed.sql Mixed' })
    end,
  },
  {
    'a new name of a connection goes to its consoles, its history and the last files',
    function()
      world.add_connection('early')
      local env, home = world.fresh_home()
      local first = world.editor({ env = env })
      open_files(first, 'named', { 'early' })
      first:type('gg<CR>')
      first:sees('1 row,')
      first:command('Querent console early more')
      first:sees('console more early ×')
      first:type('iselect 2;<Esc>')
      first:until_true('return vim.uv.fs_stat(vim.api.nvim_buf_get_name(0)) ~= nil')
      first:command('qall')
      assert(first:has_ended())

      local second = world.editor({ env = env })
      second:command('Querent rename early late')
      second:sees_no('early')
      assert(vim.wait(10000, function()
        return vim.uv.fs_stat(home .. '/history/late.jsonl') ~= nil
      end, 20), 'the history has the old name')
      equal(vim.uv.fs_stat(home .. '/consoles/more/early'), nil)
      second:command('Querent')
      second:sees('Enter reopens')
      second:type('<CR>')
      second:sees('console more late ×')
      equal(tabs(second), { 'named1.sql late', 'more.sql late' })
    end,
  },
  {
    'gd shows a table in the list of connections, and does the usual on everything else',
    function()
      local text = 'select o.id\nfrom orders o\njoin cheap c on true;\nselect relname from pg_class;\n'
      local editor = world.with('shop', text, { env = world.fresh_home(), height = 40 })
      -- Completion knows the tables once the catalog is there.
      editor:until_true([[
        local client = vim.lsp.get_clients({ name = 'querent' })[1]
        local at = { uri = vim.uri_from_bufnr(0), position = { line = 1, character = 6 } }
        local found = client and client:request_sync('querent/tableAt', at, 2000, 0)
        return found ~= nil and type(found.result) == 'table'
      ]])
      -- On the other name of the table: to where it stands first, as in every file.
      editor:type('2G$gd')
      editor:until_true('return vim.deep_equal(vim.api.nvim_win_get_cursor(0), { 1, 7 })')
      equal(editor:lua('return #vim.api.nvim_list_wins()'), 1)
      editor:type('2G0wgd')
      editor:sees('▾ orders')
      editor:sees('customer_id')
      editor:until_true('return vim.api.nvim_get_current_line():find("orders", 1, true) ~= nil')
      editor:type('<C-w>k')
      editor:command('wincmd l')
      editor:type('3G0wgd')
      editor:sees('▾ cheap')
      editor:command('wincmd l')
      editor:type('4G03wgd')
      editor:until_true('return vim.api.nvim_get_current_line():find("▾ pg_class", 1, true) ~= nil')
      -- "Go to definition" of the menu, and the key of DataGrip while typing.
      editor:command('Querent')
      editor:until_true('return vim.b.querent == "shop"')
      editor:command('call cursor(2, 8)')
      editor:command('lua vim.lsp.buf.definition()')
      editor:until_true('return vim.api.nvim_get_current_line():find("▾ orders", 1, true) ~= nil')
      editor:command('Querent')
      editor:until_true('return vim.b.querent == "shop"')
      editor:command('call cursor(3, 6)')
      editor:type('i')
      vim.fn.chansend(editor.job, '\27[98;9u')
      editor:until_true('return vim.api.nvim_get_current_line():find("▾ cheap", 1, true) ~= nil')
      equal(editor:lua('return vim.api.nvim_buf_get_lines(vim.fn.bufnr("sql"), 2, 3, false)'), { 'join cheap c on true;' })
    end,
  },
}
