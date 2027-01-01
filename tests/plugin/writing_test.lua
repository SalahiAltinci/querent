--- What helps while writing: completion, marks, keys.
local world = require('world')
local equal = world.equal

local function write(options)
  local editor = world.editor(vim.tbl_extend('keep', options or {}, { file = world.file('write.sql', '\n') }))
  editor:command('Querent connect shop')
  editor:sees('write.sql shop')
  -- While many tests create databases, PostgreSQL can take 15 seconds for the catalog.
  editor:lua([[
    require('querent.async').go(function()
      _G.has_catalog = require('querent.client').request('querent/outline', { connection = 'shop' }) ~= nil
    end)
  ]])
  vim.wait(30000, function()
    return editor:lua('return _G.has_catalog') == true
  end, 50)
  editor:until_true('return _G.has_catalog == true')
  return editor
end

return {
  {
    'completion comes by itself also after a space and behind a join',
    function()
      local editor = write()
      editor:keys('iselect * from cust')
      editor:sees('customers')
      editor:sees('table')
      editor:keys('<CR>')
      editor:sees('from customers')
      editor:keys(' c join orders o on ')
      editor:sees('o.customer_id = c.id')
      editor:keys('<Tab>')
      editor:until_true([[return vim.api.nvim_get_current_line() == 'select * from customers c join orders o on o.customer_id = c.id']])
    end,
  },
  {
    'enter is a new line when the word is complete or none has begun',
    function()
      local editor = write()
      editor:keys('iselect * from customers')
      editor:until_true('return vim.fn.pumvisible() == 1')
      editor:keys('<CR>where ')
      editor:until_true([[return vim.api.nvim_buf_get_lines(0, 0, 2, false)[1] == 'select * from customers']])
      editor:until_true('return vim.fn.pumvisible() == 1')
      editor:keys('<CR>x')
      editor:until_true([[return vim.api.nvim_buf_get_lines(0, 1, 2, false)[1] == 'where ']])
    end,
  },
  {
    'the list still comes when the database needs a while',
    function()
      world.add_connection('sluggish', nil, { port = world.slow_port(1200) })
      local editor = world.editor({ file = world.file('slow.sql', '\n') })
      editor:command('Querent connect sluggish')
      editor:until_true([[return vim.b.querent == 'sluggish']])
      editor:keys('iselect * from cust')
      editor:sees('customers')
      -- Whoever closes it doesn't get it again.
      editor:keys('<C-e>')
      editor:sees_no('customers')
      vim.wait(700)
      equal(editor:lua('return vim.fn.pumvisible()'), 0)
    end,
  },
  {
    'columns appear right behind a dot',
    function()
      local editor = write()
      editor:keys('iselect * from orders o where o.')
      editor:sees('customer_id')
      editor:keys('<Esc>cc')
      editor:keys('select * from orders where orders.')
      editor:sees('customer_id')
      editor:keys('<Esc>cc')
      editor:keys('select * from public.')
      editor:sees('customers')
    end,
  },
  {
    'a long condition near the edge of the screen is there in full',
    function()
      local editor = write({ width = 80 })
      editor:keys('iselect * from customers customer_of_order join orders order_line on ')
      editor:sees('order_line.customer_id = customer_of_order.id')
    end,
  },
  {
    'the engine follows the text also after it has ended and come back',
    function()
      local editor = write()
      for _, edits in ipairs({ true, false }) do
        editor:keys('ccselect 1;<Esc>')
        editor:keys('<CR>')
        editor:sees('1 row')
        editor:is_done()
        world.querent('stop')
        editor:until_true([[return not require('querent.client').is_running()]])
        if edits then
          -- Without a language server, Neovim stops looking at the buffer with the first change.
          editor:keys('ccselect 2;<Esc>')
        end
        editor:keys('<CR>')
        editor:until_true([[return require('querent.client').is_running()]])
        editor:is_done()
        editor:keys('Oselect 1;<CR>select 2;<CR><CR>select 3;<Esc>jccselect * from orders o where o.')
        editor:sees('customer_id')
        editor:keys('<Esc>2Gddggyyjp')
        editor:command('let g:typed = 1')
        editor:until_true('return vim.g.typed == 1')
        editor:lua('vim.g.typed = nil')
        -- What it knows now has to be the buffer, line by line.
        editor:lua([[
          local lines = vim.api.nvim_buf_get_lines(0, 0, -1, false)
          _G.wrong = nil
          require('querent.async').go(function()
            for number, line in ipairs(lines) do
              if line:find(';$') then
                local at = require('querent.client').request('querent/statementAt', {
                  uri = vim.uri_from_bufnr(0),
                  position = { line = number - 1, character = 0 },
                }, { buffer = vim.api.nvim_get_current_buf() })
                if not at or at.text ~= line:sub(1, -2) then
                  _G.wrong = number .. ': ' .. vim.inspect({ line, at })
                end
              end
            end
            _G.wrong = _G.wrong or 'nothing'
          end)
        ]])
        editor:until_true('return _G.wrong ~= nil')
        equal(editor:lua('return _G.wrong'), 'nothing')
        editor:keys('<Esc>:%d<CR>')
      end
    end,
  },
  {
    'two problems in a line are counted and a failed statement is said once',
    function()
      local editor = write({ width = 130 })
      editor:keys('iselect nmae, town from customers;<Esc>')
      editor:sees('nmae')
      editor:sees('■ 1 of 2: There is no column `nmae`')
      editor:keys('<CR>')
      editor:sees('■ 1 of 2: column "nmae" does not exist')
      editor:until_true([[return vim.fn.screenstring(vim.fn.win_screenpos(0)[1] + 1, 1) == 's']])
    end,
  },
  {
    'cancelling works while writing too',
    function()
      local editor = write()
      editor:keys('iselect pg_sleep(60);<Esc><CR>')
      editor:sees('running')
      editor:keys('Go')
      editor:sees('-- INSERT --')
      editor:keys('<C-c>')
      editor:sees('cancelled')
      editor:sees('-- INSERT --')
      editor:keys('<C-c>')
      editor:sees_no('-- INSERT --')
    end,
  },
  {
    'its own list stays away next to a completion plugin',
    function()
      local editor = write({ before = [[package.loaded['cmp'] = {}]] })
      editor:keys('iselect * from cust')
      editor:sees('from cust')
      vim.wait(500)
      equal(editor:lua('return vim.fn.pumvisible()'), 0)
      equal(editor:lua([[return vim.lsp.get_clients({ bufnr = 0 })[1].server_capabilities.completionProvider.triggerCharacters]]), { '.', ' ' })
    end,
  },
  {
    'a wrong name is marked and K shows how a table is built',
    function()
      local editor = write()
      editor:keys('iselect nam from customers<Esc>')
      editor:sees('Did you mean `name`?')
      -- When the database needs more than a second, the engine shows what it knows by then.
      for _ = 1, 10 do
        editor:keys('K')
        local is_there = vim.wait(3000, function()
          return editor:screen():find('name text NOT NULL', 1, true) ~= nil
        end, 50)
        if is_there then
          break
        end
        editor:keys('hl')
      end
      editor:sees('name text NOT NULL')
    end,
  },
  {
    'mappings of the user win and other files have none of the keys',
    function()
      local editor = write({ before = [[vim.keymap.set('n', 'L', '<Cmd>let g:mine = 1<CR>')]] })
      editor:keys('L')
      editor:until_true('return vim.g.mine == 1')
      equal(editor:lua([[return vim.fn.maparg('<CR>', 'n') ~= '']]), true)
      editor:command('edit ' .. world.file('plain.txt', 'text\n'))
      editor:until_true('return vim.fn.expand("%:t") == "plain.txt"')
      equal(editor:lua([[return vim.fn.maparg('<CR>', 'n')]]), '')
      equal(editor:lua('return vim.wo.winbar'), '')
    end,
  },
  {
    'the window with the keys lists what they do',
    function()
      local editor = write({ height = 40 })
      editor:keys('g?')
      editor:sees('Run the statement under the cursor')
      editor:keys('q')
      editor:command('Querent')
      editor:sees('shop PostgreSQL')
      editor:keys('g?')
      editor:sees('Show the first rows of a table or view')
    end,
  },
  {
    'enter takes what exists and leaves a new name alone at the speed of a person',
    function()
      local editor = write()
      local function typed(text, wanted)
        editor:keys('<Esc>')
        editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
        editor:keys(':%d<CR>i')
        editor:sees('-- INSERT --')
        for letter in text:gmatch('.') do
          editor:keys(letter)
          vim.wait(70)
        end
        editor:keys('<CR>')
        vim.wait(60)
        editor:keys('|')
        editor:until_true([[return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\n'):find('|', 1, true) ~= nil]])
        equal(editor:lua([[return vim.api.nvim_buf_get_lines(0, 0, -1, false)]]), vim.split(wanted, '\n'), text)
      end
      typed('select * from cust', 'select * from customers|')
      typed('select * from orders where pri', 'select * from orders where price|')
      typed('select * from orders order by cust', 'select * from orders order by customer_id|')
      typed('select * from orders o jo', 'select * from orders o join|')
      -- A name that the user makes up.
      typed('select * from customers c', 'select * from customers c\n|')
      typed('select * from orders o', 'select * from orders o\n|')
      typed('select name n, id i', 'select name n, id i\n|')
      typed('select * from customers', 'select * from customers\n|')
      typed('select * from orders ', 'select * from orders \n|')
    end,
  },
  {
    'tab takes a word also where nothing is chosen',
    function()
      local editor = write()
      editor:keys('iselect * from customers c')
      editor:sees('cross join')
      editor:keys('<Tab>')
      editor:until_true([[return vim.api.nvim_get_current_line() == 'select * from customers cross join']])
    end,
  },
  {
    'an old answer does not take the list away',
    function()
      local editor = write()
      editor:keys('iselect * from cust')
      editor:sees('customers')
      editor:lua([[
        _G.answers = {}
        local its = vim.lsp.get_clients({ name = 'querent' })[1]
        for index = 1, 3 do
          local params = vim.lsp.util.make_position_params(0, its.offset_encoding)
          params.context = { triggerKind = 1 }
          its:request('textDocument/completion', params, function() table.insert(_G.answers, index) end, 0)
        end
      ]])
      editor:until_true('return #_G.answers > 0')
      vim.wait(200)
      equal(editor:lua('return _G.answers'), { 3 })
    end,
  },
}
