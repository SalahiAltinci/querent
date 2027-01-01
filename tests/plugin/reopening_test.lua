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

--- So many letters of a computer's name are in a swap file.
local KEPT = 39

--- As if another computer had written a swap file.
local function name_computer(path, name)
  local own = vim.uv.os_gethostname():sub(1, KEPT)
  local file = assert(io.open(path, 'r+b'))
  -- The name has its place in the first block.
  file:seek('set', 68)
  equal(file:read(#own), own)
  file:seek('set', 68)
  name = name:sub(1, KEPT)
  file:write(name .. ('\0'):rep(KEPT + 1 - #name))
  file:close()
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
    'a swap file that a crash has left goes without a question once the file has its text',
    function()
      local env = world.fresh_home()
      local options = { env = env, before = 'vim.o.directory = "' .. env.XDG_STATE_HOME .. '//"' }
      local first = world.editor(options)
      first:command('set swapfile')
      open_files(first, 'again', { 'shop', 'shop' })
      first:type('ggOselect 777;<Esc>')
      first:command('preserve')
      first:sees('File preserved')
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      local path = world.folder .. '/files/again2.sql'
      -- What `R` at the question of Neovim and `:w` do.
      local text = vim.fn.readfile(path)
      table.insert(text, 1, 'select 777;')
      local second = world.editor(options)
      equal(second:lua('return #vim.fn.swapfilelist()'), 2)
      equal(second:lua('return require("querent.reopen").closed()[1].swap ~= nil or require("querent.reopen").closed()[2].swap ~= nil'), true)
      vim.fn.writefile(text, path)
      second:command('Querent')
      second:sees('Enter reopens again1')
      second:type('<CR>')
      second:sees('2 again2.sql')
      equal(tabs(second), { 'again1.sql shop', 'again2.sql shop' })
      second:sees_no('wasn\'t saved')
      equal(second:lua('return #vim.fn.swapfilelist()'), 0)
    end,
  },
  {
    'a computer with a long name knows what its own crash has left',
    function()
      local env = world.fresh_home()
      local options = { env = env }
      local first = world.editor(options)
      first:command('set swapfile')
      open_files(first, 'long', { 'shop' })
      first:type('ggOselect 777;<Esc>')
      first:command('preserve')
      first:sees('File preserved')
      local path = first:lua('return vim.fn.swapfilelist()')[1]
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      local name = ('a-name-that-somebody-else-gives'):rep(2)
      name_computer(path, name)
      options.before = ('vim.uv.os_gethostname = function() return %q end'):format(name)
      local second = world.editor(options)
      second:command('Querent')
      second:sees('Enter reopens long1')
      second:type('<CR>')
      second:sees('Its Neovim has ended without saving it.')
      second:answers('r')
      second:until_true('return vim.fn.getline(1) == "select 777;"')
    end,
  },
  {
    'nothing of another computer is deleted, and one hears that a file may be open there',
    function()
      local env = world.fresh_home()
      local options = { env = env, before = 'vim.o.directory = "' .. env.XDG_STATE_HOME .. '//"' }
      local first = world.editor(options)
      first:command('set swapfile')
      open_files(first, 'far', { 'shop', 'shop', 'shop' })
      first:type('ggOselect 777;<Esc>')
      first:command('preserve')
      first:sees('File preserved')
      local paths = first:lua('return vim.fn.swapfilelist()')
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      equal(#paths, 3)
      for _, path in ipairs(paths) do
        name_computer(path, 'faraway')
      end
      local function all_there(editor)
        for _, path in ipairs(paths) do
          assert(vim.uv.fs_stat(path), path .. ' is gone')
        end
        equal(editor:lua('return vim.api.nvim_get_mode().mode'), 'n')
      end
      local second = world.editor(options)
      second:command('Querent')
      second:sees('Enter reopens far1')
      second:type('<CR>')
      second:sees('may be open on the computer faraway too')
      second:sees('It is from the computer faraway, where the file may still be open.')
      second:answers('o')
      second:sees_no('It is from the computer')
      second:until_true('return vim.fn.expand("%:t") == "far3.sql"')
      equal(tabs(second), { 'far1.sql shop', 'far2.sql shop', 'far3.sql shop' })
      equal(second:lua('return vim.fn.getline(1)'), 'select 1;')
      all_there(second)
      second:type('gX')
      second:until_true('return #require("querent.buffers").tabs() == 2')
      second:type('gb')
      second:sees('far3.sql  shop  has unsaved text')
      second:type('far3<CR>')
      second:sees('It is from the computer')
      second:answers('r')
      second:until_true('return vim.fn.getline(1) == "select 777;"')
      second:command('w')
      second:until_true('return not vim.bo.modified')
      all_there(second)
    end,
  },
  {
    'a Mac knows its swap files again when a network has given it another name',
    function()
      local is_mac = vim.uv.os_uname().sysname == 'Darwin'
      local env, home = world.fresh_home()
      local before = 'vim.o.directory = "' .. env.XDG_STATE_HOME .. '//"'
      local first = world.editor({
        env = env,
        before = before .. " vim.uv.os_gethostname = function() return 'mac.home' end",
      })
      first:command('set swapfile')
      open_files(first, 'moved', { 'shop', 'shop' })
      first:type('ggOselect 777;<Esc>')
      first:command('preserve')
      first:sees('File preserved')
      first:until_true('return #vim.fn.glob(vim.fn.stdpath("state") .. "/querent/open/*.json") > 0')
      local paths = first:lua('return vim.fn.swapfilelist()')
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      for _, path in ipairs(paths) do
        name_computer(path, 'mac.home')
      end
      local second = world.editor({ env = env, before = before })
      second:command('Querent')
      second:sees('Enter reopens moved1')
      second:type('<CR>')
      if is_mac then
        second:sees('Its Neovim has ended without saving it.')
        equal(second:screen():find('mac.home', 1, true), nil)
        -- The name is one of this Mac only, whoever else uses the same folder.
        local known = vim.json.decode(assert(io.open(home .. '/computers.json')):read('*a'))
        equal(vim.tbl_count(known), 1)
        equal(vim.tbl_count(select(2, next(known))) >= 1, true)
      else
        second:sees('the computer mac.home')
      end
    end,
  },
  {
    'a file that is open already keeps its text when it is reopened next to an old swap file',
    function()
      local env = world.fresh_home()
      local options = { env = env, before = 'vim.o.directory = "' .. env.XDG_STATE_HOME .. '//"' }
      local first = world.editor(options)
      first:command('set swapfile')
      open_files(first, 'both', { 'shop', 'shop' })
      first:type('ggOselect 777;<Esc>')
      first:command('preserve')
      first:sees('File preserved')
      vim.uv.kill(first:lua('return vim.uv.os_getpid()'), 'sigkill')
      assert(first:has_ended())
      local second = world.editor(options)
      second:lua([[
        vim.opt.shortmess:append('A')
        vim.o.hidden = true
        _G.offers = require('querent.reopen').offers()
        vim.cmd.edit(...)
        vim.api.nvim_buf_set_lines(0, 0, 1, false, { 'select 555;' })
        vim.schedule(function() require('querent.reopen').open(offers[1]) end)
      ]], world.folder .. '/files/both2.sql')
      second:until_true('return #require("querent.buffers").tabs() == 2')
      vim.wait(300)
      second:sees_no('wasn\'t saved')
      equal(second:lua('return vim.fn.getbufline("both2.sql", 1)'), { 'select 555;' })
      equal(#second:lua('return vim.fn.swapfilelist()'), 1)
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
    'a console keeps its name when its file can\'t get another one, and is asked about again when it has changed',
    function()
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select 1;\n', { env = env })
      editor:command('Querent console shop notes')
      editor:sees('console notes')
      editor:type('iselect 5;<Esc>')
      local folder = home .. '/consoles/more/shop'
      local path = folder .. '/notes.sql'
      assert(vim.wait(5000, function()
        return vim.uv.fs_stat(path) ~= nil
      end, 20))
      vim.wait(700)
      vim.uv.fs_chmod(folder, tonumber('500', 8))
      editor:lua([[
        vim.ui.input = function(_, done) done('other') end
        vim.schedule(function() require('querent.consoles').rename_one('shop', 'notes') end)
      ]])
      editor:sees('the console keeps its name, because its file')
      vim.uv.fs_chmod(folder, tonumber('700', 8))
      equal(editor:lua('return { vim.fn.expand("%:t"), vim.fn.getline(1) }'), { 'notes.sql', 'select 5;' })
      editor:lua([[require('querent.async').go(require('querent.consoles').remove, 'shop', 'notes')]])
      editor:sees('with 1 line for good')
      vim.fn.writefile({ 'select 5;', 'select 6;' }, path)
      editor:answers('y')
      editor:sees('Another Neovim has just written into it.')
      editor:sees('with 2 lines for good')
      equal(vim.fn.readfile(path), { 'select 5;', 'select 6;' })
      editor:answers('<CR>')
      editor:sees_no('for good')
      equal(vim.fn.readfile(path), { 'select 5;', 'select 6;' })
      editor:lua([[require('querent.async').go(require('querent.consoles').remove, 'shop', 'notes')]])
      editor:sees('with 2 lines for good')
      editor:answers('y')
      assert(vim.wait(5000, function()
        return vim.uv.fs_stat(path) == nil
      end, 20))
    end,
  },
  {
    'the outcome of the first statement in a new console stays when Neovim looks at its files',
    function()
      world.add_connection('fresh')
      local editor = world.editor({ env = world.fresh_home() })
      editor:command('Querent console fresh')
      editor:until_true('return vim.b.querent == "fresh"')
      editor:type('iselect 5;<Esc><CR>')
      editor:sees('1 row,')
      editor:is_done()
      equal(editor:lua([[
        local before = { vim.b.changedtick, vim.bo.modified }
        -- It does so by itself when a file has changed, and when one comes back to its window.
        vim.cmd.checktime()
        return { vim.b.changedtick - before[1], before[2], vim.uv.fs_stat(vim.api.nvim_buf_get_name(0)).mode % 512 }
      ]]), { 0, false, tonumber('600', 8) })
      editor:sees('1 row,')
    end,
  },
  {
    'a console that another Neovim has deleted or renamed keeps its text when it gets another name here',
    function()
      local env, home = world.fresh_home()
      local folder = home .. '/consoles/more/shop'
      local editor = world.with('shop', 'select 1;\n', { env = env })
      editor:command('Querent console shop notes')
      editor:sees('console notes')
      editor:type('iselect 5;<CR>select 6;<Esc>')
      assert(vim.wait(5000, function()
        return vim.uv.fs_stat(folder .. '/notes.sql') ~= nil
      end, 20))
      editor:until_true('return not vim.bo.modified')
      local function rename(from, to)
        editor:lua(
          [[
            local from, to = ...
            vim.ui.input = function(_, done) done(to) end
            require('querent.consoles').rename_one('shop', from)
          ]],
          from,
          to
        )
        return editor:lua([[return { vim.fn.expand('%:t'), vim.fn.getline(1, '$'), vim.bo.modified }]])
      end
      vim.uv.fs_rename(folder .. '/notes.sql', folder .. '/elsewhere.sql')
      equal(rename('notes', 'other'), { 'other.sql', { 'select 5;', 'select 6;' }, false })
      equal(vim.fn.readfile(folder .. '/other.sql'), { 'select 5;', 'select 6;' })
      equal(vim.fn.readfile(folder .. '/elsewhere.sql'), { 'select 5;', 'select 6;' })
      -- It goes on being saved, and a second time it just moves.
      editor:type('Goselect 7;<Esc>')
      assert(vim.wait(5000, function()
        return #vim.fn.readfile(folder .. '/other.sql') == 3
      end, 20))
      equal(rename('other', 'third'), { 'third.sql', { 'select 5;', 'select 6;', 'select 7;' }, false })
      equal(vim.uv.fs_stat(folder .. '/other.sql'), nil)
      -- With text that isn't saved yet.
      vim.uv.fs_unlink(folder .. '/third.sql')
      editor:lua([[vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'select 8;' })]])
      equal(rename('third', 'fourth'), { 'fourth.sql', { 'select 8;' }, false })
      equal(vim.fn.readfile(folder .. '/fourth.sql'), { 'select 8;' })
    end,
  },
  {
    'a console that can not be saved says so once, and is saved when that works again',
    function()
      local env, home = world.fresh_home()
      local folder = home .. '/consoles/more/shop'
      local path = folder .. '/notes.sql'
      local editor = world.with('shop', 'select 1;\n', { env = env })
      editor:command('Querent console shop notes')
      editor:sees('console notes')
      vim.uv.fs_chmod(folder, tonumber('500', 8))
      editor:type('iselect 5;')
      editor:sees("this console can't be saved")
      editor:sees('E212')
      -- Typing goes on.
      editor:type(' -- more<Esc>')
      editor:lua([[require('querent.util').clear_message()]])
      editor:sees_no("can't be saved")
      editor:type('A, again<Esc>')
      vim.wait(800)
      equal(editor:screen():find("can't be saved", 1, true), nil, 'it is said once')
      editor:sees('console notes+ shop')
      equal(vim.uv.fs_stat(path), nil)
      vim.uv.fs_chmod(folder, tonumber('700', 8))
      editor:type('A.<Esc>')
      editor:until_true('return not vim.bo.modified')
      equal(vim.fn.readfile(path), { 'select 5; -- more, again.' })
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
    'gd says so while the tables are still being read',
    function()
      local editor = world.with('shop', 'select id\nfrom orders;\n', { env = world.fresh_home() })
      -- The engine waits for half a second, and its answer comes from here.
      editor:lua([[
        local client = require('querent.client')
        local send = client.send
        client.send = function(method, params, options, done)
          if method == 'querent/tableAt' then
            return done({ reading = true })
          end
          return send(method, params, options, done)
        end
      ]])
      editor:type('jwgd')
      editor:sees('the tables of `shop` are still being read')
      equal(editor:lua('return vim.api.nvim_win_get_cursor(0)'), { 2, 5 })
    end,
  },
  {
    'the keys of Neovim for a definition say so where there is no table',
    function()
      local editor = world.with('shop', 'select id\nfrom orders;\n', { env = world.fresh_home() })
      editor:knows_the_table_at(1, 5)
      editor:command('lua vim.lsp.buf.definition()')
      editor:sees('No definition found')
      editor:type('<C-]>')
      editor:sees('E433')
      local messages = editor:lua('return vim.fn.execute("messages")')
      equal(messages:find('attempt to', 1, true), nil, messages)
      equal(messages:find('traceback', 1, true), nil, messages)
      equal(editor:lua('return vim.api.nvim_win_get_cursor(0)'), { 1, 0 })
    end,
  },
  {
    'gd shows a table in the list of connections, and does the usual on everything else',
    function()
      local text = 'select o.id\nfrom orders o\njoin cheap c on true;\nselect relname from pg_class;\n'
      local editor = world.with('shop', text, { env = world.fresh_home(), height = 40 })
      editor:knows_the_table_at(1, 6)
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
      editor:sends('\27[98;9u')
      editor:until_true('return vim.api.nvim_get_current_line():find("▾ cheap", 1, true) ~= nil')
      equal(editor:lua('return vim.api.nvim_buf_get_lines(vim.fn.bufnr("sql"), 2, 3, false)'), { 'join cheap c on true;' })
    end,
  },
}
