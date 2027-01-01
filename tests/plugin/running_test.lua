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
      ]]), 4)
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
      editor:sees('row 1 · name')
      editor:sees('Eve')
      editor:is_done()
      equal(name_of_first():find('Ada') ~= nil, true)
      editor:command('Querent rollback')
      editor:sees('the changes are undone')
      editor:sees_no('transaction open')
    end,
  },
  {
    'at no width is a letter of a statement hidden, and its outcome is whole or a sign',
    function()
      local lines = {}
      for length = 34, 76, 4 do
        local start = ("select %d as n where '日本' <> '"):format(length)
        table.insert(lines, start .. ('x'):rep(length - vim.fn.strdisplaywidth(start) - 2) .. "';")
      end
      table.insert(lines, "select 1 as n where '" .. ('日本'):rep(9) .. "' <> '';")
      table.insert(lines, "select 1 / 0 as nothing, 'a long one' as more, 'a longer one' as most;")
      local editor = with('shop', table.concat(lines, '\n') .. '\n', { width = 150, height = 50 })
      editor:type('VG<CR>')
      editor:sees('division by zero')
      editor:is_done()
      vim.wait(300)
      editor:lua('vim.cmd("only | vnew | wincmd p | normal! gg0")')
      local found = {}
      for _, options in ipairs({
        'wrap',
        'number signcolumn=yes:2',
        'linebreak breakindent showbreak=>>',
        'nolinebreak nobreakindent showbreak= list listchars=eol:$',
        'nolist nonumber signcolumn=no nowrap',
        'number',
      }) do
        editor:lua('vim.cmd("setlocal " .. ...)', options)
        local seen = editor:lua([[
          local window, seen = vim.api.nvim_get_current_win(), {}
          local wraps = vim.wo.wrap
          for width = 40, 120 do
            vim.api.nvim_win_set_width(window, width)
            vim.cmd.redraw()
            local info = vim.fn.getwininfo(window)[1]
            for number, line in ipairs(vim.api.nvim_buf_get_lines(0, 0, -1, false)) do
              local from = vim.fn.screenpos(window, number, 1).row
              local cells = {}
              local rows = vim.api.nvim_win_text_height(window, { start_row = number - 1, end_row = number - 1 }).all
              for row = from, from + rows - 1 do
                for column = info.textoff + 1, width do
                  table.insert(cells, vim.fn.screenstring(row, info.wincol - 1 + column))
                end
              end
              -- What the window adds at the ends of its rows.
              local text, whole = table.concat(cells):gsub('[ >$]', ''), line:gsub('[ >]', '')
              if text:sub(1, #whole) == whole then
                local rest = text:sub(#whole + 1)
                seen[rest] = (seen[rest] or 0) + 1
              elseif wraps or not vim.startswith(whole, text) then
                return ('%d columns: %s\n%s'):format(width, line, text)
              end
            end
          end
          return seen
        ]])
        assert(type(seen) == 'table', options .. ': ' .. tostring(seen))
        for rest, count in pairs(seen) do
          -- On a busy computer one of them can take a second or two.
          rest = rest:gsub('[%d.]+m?s$', 'ms')
          assert(vim.list_contains({ '', '1row,ms', '1row', '✓', 'failed', '✗' }, rest), options .. ': ' .. rest)
          found[rest] = (found[rest] or 0) + count
        end
      end
      for _, form in ipairs({ '', '1row,ms', '1row', '✓', 'failed', '✗' }) do
        assert(found[form], form .. ' was never there: ' .. vim.inspect(found))
      end
    end,
  },
  {
    'the outcomes of statements in one line stand in their order, and none is cut',
    function()
      world.fill()
      local editor = with('shop', 'update t set id = 1 where id = 1; select 2 as b;\n', { width = 150 })
      editor:type('V<CR>')
      editor:sees('statement 2 of 2')
      editor:is_done()
      editor:sees('select 2 as b;   1 row changed, ')
      editor:lua('vim.cmd("only | vnew | wincmd p")')
      local seen = editor:lua([[
        local window, seen = vim.api.nvim_get_current_win(), {}
        for width = 50, 110 do
          vim.api.nvim_win_set_width(window, width)
          vim.cmd.redraw()
          local at, cells = vim.fn.screenpos(window, 1, 1), {}
          for column = at.col, at.col + width - 1 do
            table.insert(cells, vim.fn.screenstring(at.row, column))
          end
          local rest = table.concat(cells):match('as b;(.*)$'):gsub('[%d.]+ m?s', 'ms'):gsub('%s+$', '')
          if seen[#seen] ~= rest then
            table.insert(seen, rest)
          end
        end
        return seen
      ]])
      equal(seen, { '', ' ✓ ✓', '   1 row changed   1 row', '   1 row changed, ms   1 row, ms' })
    end,
  },
  {
    'enter in an error goes to where the statement is by now',
    function()
      local editor = with('shop', 'select 1;\nselect pg_sleep(4);\nselect nope;\n')
      local function place()
        return editor:lua('return { vim.w.querent or "file", vim.api.nvim_win_get_cursor(0) }')
      end
      editor:type('jVj<CR>')
      world.until_it_runs('select pg_sleep(4)')
      editor:type('ggOselect 0;<CR>select 00;<Esc>')
      editor:sees('goes to line 5')
      editor:is_done()
      -- And once more after the end.
      editor:type('ggO-- above<Esc>')
      editor:sees('-- above')
      editor:type('<C-w>b')
      editor:until_true('return vim.w.querent == "results"')
      editor:type('<CR>')
      editor:until_true('return vim.w.querent == nil')
      equal(place(), { 'file', { 6, 7 } })
      -- Nobody knows the place in another text.
      editor:type('A, 1<Esc>')
      editor:sees('nope;, 1')
      editor:type('0wcwother<Esc>')
      editor:sees('select other')
      editor:type('<C-w>b')
      editor:until_true('return vim.w.querent == "results"')
      editor:type('<CR>')
      editor:sees('the statement has changed since it ran')
      equal(place()[1], 'results')
    end,
  },
  {
    'the line above the rows has the whole outcome when the file has no room for it',
    function()
      world.fill()
      local long = (' and 1 = 1'):rep(9) .. ';'
      local editor = with(
        'shop',
        ('select 1 as n where true%s\ndelete from t where id > 999%s\nselect 1 / 0 where true%s\nselect pg_sleep(30) where true%s\n'):format(
          long,
          long,
          long,
          long
        ),
        { width = 118 }
      )
      for line, outcome in ipairs({ '1 row · %d+ ms', '0 rows changed · %d+ ms', 'failed' }) do
        editor:type(line .. 'G<CR>')
        editor:sees(line == 3 and 'division by zero' or line == 2 and '0 rows changed ·' or '1 row ·')
        editor:is_done()
        vim.wait(300)
        assert(editor:screen():find('shop  ' .. outcome), editor:screen())
        assert(editor:screen():find(long .. ' *\n') or editor:screen():find(long .. ' [✓✗]'), editor:screen())
      end
      editor:type('4G<CR>')
      world.until_it_runs('select pg_sleep(30)')
      editor:type('<C-c>')
      editor:sees('shop  cancelled')
      editor:is_done()
      vim.wait(300)
      assert(editor:screen():find(long, 1, true), editor:screen())
    end,
  },
  {
    'what became of a statement never stands at another one, whatever happened to the text',
    function()
      world.fill()
      local other = 'delete from t where id > 2 and id < 9 and id <> 4 and id <> 5 and id <> 6 and id <> 7 and id = 3;'
      for _, its in ipairs({
        { '<CR>', 'dd' },
        { '<CR>', 'Oselect 1;<Esc>' },
        { '<CR>', 'menu' },
        -- The second one begins after the change.
        { 'Vj<CR>', 'dd', 'select pg_sleep(4);\nselect pg_sleep(1);\n' },
        { 'Vj<CR>', 'dd', 'select pg_sleep(4);\nselect nope;\n' },
        -- Another program changes the text, so Neovim tells nobody.
        { '<CR>', 'lua' },
        { 'Vj<CR>', 'lua', 'select pg_sleep(4);\nselect pg_sleep(1);\n' },
      }) do
        local editor = with('shop', (its[3] or 'select pg_sleep(4);\n') .. other .. '\nselect 3;\n', { width = 100 })
        editor:lua('_G.file = vim.api.nvim_get_current_buf()')
        editor:type(its[1])
        world.until_it_runs('select pg_sleep(4)')
        if its[2] == 'lua' then
          editor:command('Querent')
          editor:sees('shop PostgreSQL')
          -- Whoever goes back to the file finds no marks at all. So this stays in the other window.
          editor:lua('vim.api.nvim_buf_set_lines(file, 0, 1, false, {})')
        elseif its[2] == 'menu' then
          -- While the menu of a completion is open, Neovim tells of changes in another way.
          editor:type('A')
          editor:lua("vim.schedule(function() vim.fn.complete(vim.fn.col('.'), { ' -- eleven', ' -- twelve' }) end)")
          editor:sees(' -- twelve')
        else
          editor:type(its[2])
        end
        -- Twice, because it is gone for a moment between two statements.
        for _ = 1, 2 do
          editor:sees_no(' running ')
          vim.wait(400)
        end
        equal(editor:lua('return #vim.diagnostic.get(file)'), 0, its[3])
        local places = editor:lua([[
          local names = vim.api.nvim_get_namespaces()
          return vim.tbl_map(function(mark)
            return mark[2]
          end, vim.tbl_filter(function(mark)
            return mark[4].virt_text ~= nil
          end, vim.api.nvim_buf_get_extmarks(file, names['querent.run'], 0, -1, { details = true })))
        ]])
        -- The second of two has moved up, and is still the same.
        equal(places, its[2] == 'lua' and its[3] and { 0 } or {}, vim.inspect(its) .. editor:screen())
        world.close_all()
      end
    end,
  },
  {
    'an outcome comes with the rows, and only the highlight stays a little longer',
    function()
      local editor = with('shop', 'select 1;\nselect pg_sleep(6);\n')
      -- Here that is much longer, and the statement takes no time, however busy the computer is.
      editor:lua([[
        local defer, now = vim.defer_fn, vim.uv.hrtime
        vim.uv.hrtime = function()
          return debug.getinfo(2, 'S').source:find('run.lua') and 0 or now()
        end
        vim.defer_fn = function(work, wait)
          return defer(work, wait <= 150 and debug.getinfo(2, 'S').source:find('run.lua') and 3000 or wait)
        end
      ]])
      local function highlighted()
        return editor:lua([[
          local found = vim.api.nvim_buf_get_extmarks(0, vim.api.nvim_get_namespaces()['querent.run'], 0, -1, { details = true })
          return vim.tbl_map(function(mark)
            return mark[2]
          end, vim.tbl_filter(function(mark)
            return mark[4].hl_group == 'QuerentRunning'
          end, found))
        ]])
      end
      editor:type('<CR>')
      editor:sees('1 row ·')
      editor:sees('select 1;   1 row, ')
      equal(highlighted(), { 0 })
      editor:is_done()
      -- And its end isn't that of another statement, which has the same place by now.
      editor:type('dd<CR>')
      world.until_it_runs('select pg_sleep(6)')
      vim.wait(3300)
      equal(highlighted(), { 0 })
      editor:sees('running')
      equal(editor:screen():find(';   1 row, ', 1, true), nil)
      editor:sees('select pg_sleep(6);   1 row, 6')
    end,
  },
  {
    'the outcome goes with its line when another program replaces that',
    function()
      local editor = with('shop', 'select 1 as n;\nselect 2;\n')
      editor:type('<CR>')
      editor:sees(';   1 row, ')
      editor:is_done()
      vim.wait(300)
      editor:lua('_G.file = vim.api.nvim_get_current_buf()')
      editor:type('<C-w>j')
      editor:lua('vim.api.nvim_buf_set_lines(file, 0, 0, false, { "-- above" })')
      editor:sees('select 1 as n;   1 row, ')
      editor:lua('vim.api.nvim_buf_set_lines(file, 1, 2, false, { "delete from t;" })')
      editor:sees('delete from t;')
      editor:sees_no(';   1 row, ')
      -- Nor does it come back with the next size of the window.
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      vim.wait(300)
      equal(editor:screen():find(';   1 row, ', 1, true), nil)
    end,
  },
  {
    'leaving with an open transaction asks and enter stays',
    function()
      local editor = with('shop', 'begin;\nupdate customers set name = \'Eve\' where id = 1;\n')
      editor:keys('g<CR>')
      editor:sees('transaction open')
      editor:is_done()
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
      editor:is_done()
      editor:command('Querent connect reports')
      editor:sees('has an open transaction on shop')
      editor:answers('c')
      editor:until_true('return vim.b.querent == "reports"')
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
      editor:is_done()
      editor:command('bdelete')
      editor:sees('still has an open transaction')
      editor:command('edit ' .. world.folder .. '/files/' .. name)
      editor:sees('transaction open')
    end,
  },
  {
    'a file can be closed while its statement runs and right after its end',
    function()
      for _, seconds in ipairs({ '0.6', '0' }) do
        local editor = with('shop', ('select 7 as seven, pg_sleep(%s);\n'):format(seconds))
        editor:keys('<CR>')
        editor:until_true([[
          local session = require('querent.buffers').current_session()
          return session and session.current and session.current.sql ~= nil
        ]])
        editor:command('bdelete')
        editor:sees(' seven ')
        -- What became of it is written into the file only some time after its end.
        vim.wait(400)
        equal(editor:lua([[return vim.fn.execute('messages')]]):find('Invalid'), nil, seconds)
        world.close_all()
      end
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
      editor:is_done()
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
