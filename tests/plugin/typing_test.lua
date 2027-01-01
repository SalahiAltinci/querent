--- The way back from windows in which somebody types: the cursor and the mode are what they were.
local world = require('world')
local equal = world.equal

local TEXT = 'select 7; select :id;\nselect 1;\n'

--- Line, column and mode, once no window is open any more.
local function place(editor)
  editor:until_true([[
    return #vim.iter(vim.api.nvim_list_wins()):filter(function(window)
      local config = vim.api.nvim_win_get_config(window)
      return config.relative ~= '' and config.focusable
    end):totable() == 0
  ]])
  vim.wait(60)
  return editor:lua([[
    local cursor = vim.api.nvim_win_get_cursor(0)
    return { cursor[1], cursor[2], vim.api.nvim_get_mode().mode:sub(1, 1) }
  ]])
end

--- Puts the cursor there, and begins to type if that is wanted.
local function go(editor, column, is_typing)
  editor:keys('<Esc>')
  editor:until_true([[return vim.api.nvim_get_mode().mode == 'n']])
  editor:lua('vim.api.nvim_win_set_cursor(0, { 1, ... })', column)
  if is_typing then
    editor:keys('i')
    editor:until_true([[return vim.api.nvim_get_mode().mode == 'i']])
  end
end

local function has_run(editor, sql)
  editor:until_true([[
    local session = require('querent.buffers').current_session()
    return session.order == nil and session.current ~= nil and session.current.sql == ...
  ]], sql)
end

return {
  {
    'after the window of the values has closed, the same key runs the same statement as before',
    function()
      local editor = world.with('shop', TEXT, { env = world.fresh_home() })
      local first, last = #'select 7; ', #'select 7; select :id;' - 1
      for _, is_typing in ipairs({ false, true }) do
        local key = is_typing and '<C-j>' or '<CR>'
        for _, column in ipairs({ first, first + 4, last }) do
          local before = { 1, column, is_typing and 'i' or 'n' }
          local what = ('column %d %s'):format(column, before[3])
          go(editor, column, is_typing)
          for _, leaves in ipairs({ '<Esc>', '<C-c>' }) do
            editor:keys(key)
            editor:sees('Values for shop')
            editor:keys(leaves)
            editor:sees_no('Values for shop')
            equal(place(editor), before, what .. leaves)
          end
          -- Whoever goes on with the keys right behind each other gets the same.
          for value = 1, 3 do
            editor:keys(key)
            editor:sees('Values for shop')
            vim.wait(350)
            editor:keys(value .. '<CR>')
            editor:sees_no('Values for shop')
            has_run(editor, ('select %d'):format(value))
            equal(place(editor), before, what)
          end
        end
      end
    end,
  },
  {
    'whoever runs something again over changed rows goes on as before, whatever the answer is',
    function()
      world.querent('run', 'shop', 'drop table if exists typed')
      world.querent('run', 'shop', "create table typed as select 1 as id, 'Ada' as name")
      world.querent('run', 'shop', 'alter table typed add primary key (id)')
      local sql = 'select * from typed'
      local editor = world.with('shop', sql .. ';\n', { env = world.fresh_home() })
      local function change()
        editor:keys('<C-w>j')
        editor:sees('i change')
        editor:keys('gg<Tab>AX<CR>')
        editor:sees('1 changed')
        editor:keys('<C-w>k')
        editor:until_true('return vim.w.querent == nil')
      end
      local function begin(column, is_typing)
        go(editor, math.min(column, #sql))
        if is_typing then
          editor:keys(column > #sql and 'a' or 'i')
          editor:until_true([[return vim.api.nvim_get_mode().mode == 'i']])
        end
      end
      editor:keys('<CR>')
      has_run(editor, sql)
      for _, is_typing in ipairs({ true, false }) do
        for _, column in ipairs({ 4, is_typing and #sql + 1 or #sql }) do
          local before = { 1, column, is_typing and 'i' or 'n' }
          change()
          begin(column, is_typing)
          local function answers(list)
            editor:keys(is_typing and '<C-j>' or '<CR>')
            for _, answer in ipairs(list) do
              editor:sees(answer[1])
              editor:answers(answer[2])
              editor:sees_no(answer[1])
            end
            editor:is_done()
            equal(place(editor), before, vim.inspect({ before, list }))
          end
          answers({ { 'Throw them away', '<CR>' } })
          editor:sees('1 changed')
          answers({ { 'Throw them away', 's' }, { 'Save on shop', '<CR>' } })
          editor:sees('1 changed')
          answers({ { 'Throw them away', 's' }, { 'Save on shop', 'y' } })
          editor:sees_no('1 changed')
          editor:keys('<Esc>')
          change()
          begin(column, is_typing)
          answers({ { 'Throw them away', 'd' } })
          editor:sees_no('1 changed')
          editor:keys('<Esc>')
        end
      end
    end,
  },
  {
    'an Enter that comes together with the key that closes a window runs no other statement',
    function()
      -- The letters have more than one byte.
      local text = "select 'ä'; select 'ö', 'é'; select :id;\n"
      local editor = world.with('shop', text, { env = world.fresh_home() })
      local second, last = text:find("select 'ö'", 1, true) - 1, text:find("'é'", 1, true)
      for _, column in ipairs({ second, second + 8, last }) do
        for _, keys in ipairs({ 'gh<Esc><CR>', 'gb<C-c><CR>', 'gs<Esc><CR>' }) do
          go(editor, column)
          editor:lua('require("querent.buffers").current_session().current = nil')
          editor:keys(keys)
          has_run(editor, "select 'ö', 'é'")
          equal(place(editor), { 1, column, 'n' }, keys .. column)
        end
      end
      local third = text:find('select :id', 1, true) - 1
      for _, column in ipairs({ third, third + 5, #text - 3 }) do
        for _, keys in ipairs({ '<Esc><CR>', '<C-c><CR>', '<CR><CR>' }) do
          editor:is_done()
          go(editor, column)
          editor:lua('require("querent.buffers").current_session().current = nil')
          editor:keys('<CR>')
          editor:sees('Values for shop')
          vim.wait(350)
          editor:keys(keys == '<CR><CR>' and '5<CR><CR>' or keys)
          vim.wait(400)
          -- The Enter may open the window again.
          if editor:screen():find('Values for shop', 1, true) then
            editor:keys('<Esc>')
          end
          equal(place(editor), { 1, column, 'n' }, keys .. column)
          local result = editor:result()
          equal(result ~= vim.NIL and result.sql or 'select 5', 'select 5')
        end
      end
    end,
  },
  {
    'the cursor stays when the history, the tabs or the connections were open',
    function()
      local editor = world.with('shop', TEXT, { env = world.fresh_home() })
      editor:keys('j<CR>')
      has_run(editor, 'select 1')
      local last = #'select 7; select :id;' - 1
      local windows = { gh = 'History', gb = 'Files with a connection', gs = 'Connection for' }
      for keys, title in pairs(windows) do
        for _, column in ipairs({ 0, 14, last }) do
          for _, leaves in ipairs({ '<Esc>', '<C-c>' }) do
            go(editor, column)
            editor:keys(keys)
            editor:sees(title)
            editor:keys('x')
            vim.wait(60)
            editor:keys(leaves)
            editor:sees_no(title)
            equal(place(editor), { 1, column, 'n' }, keys .. leaves .. column)
          end
        end
        if keys ~= 'gh' then
          -- What is chosen is what is there already.
          go(editor, 14)
          editor:keys(keys)
          editor:sees(title)
          vim.wait(100)
          editor:keys('<CR>')
          editor:sees_no(title)
          equal(place(editor), { 1, 14, 'n' }, keys)
          editor:keys(keys)
          editor:sees(title)
          vim.wait(100)
          editor:click(keys == 'gb' and '│  1 sql' or '● shop', 4)
          editor:sees_no(title)
          equal(place(editor), { 1, 14, 'n' }, keys .. ' with a click')
        end
      end
    end,
  },
  {
    'a list that closes does not scroll a long line to the side',
    function()
      local editor = world.with('shop', ('select %s;\n'):format(('1234567890, '):rep(30) .. '1'), {
        env = world.fresh_home(),
        before = 'vim.o.wrap = false',
      })
      local shown = '{ vim.fn.winsaveview().leftcol, vim.fn.virtcol("."), vim.api.nvim_get_mode().mode }'
      for _, column in ipairs({ 99, 100, 149 }) do
        editor:command(('call winrestview({"leftcol": %d}) | call cursor(1, %d)'):format(column - 99, column + 1))
        editor:until_true(('return vim.fn.col(".") == %d'):format(column + 1))
        local before = editor:lua('return ' .. shown)
        for keys, title in pairs({ gh = 'History', gs = 'Connection for' }) do
          for _, leaves in ipairs({ '<Esc>', '<C-c>' }) do
            editor:type(keys)
            editor:sees(title)
            editor:answers(leaves)
            editor:sees_no(title)
            editor:until_true('return vim.api.nvim_get_mode().mode == "n"')
            editor:until_true(('return vim.deep_equal(%s, ...)'):format(shown), before)
          end
        end
      end
    end,
  },
  {
    'the cursor stays when a program has asked something in a terminal, and when a table was searched',
    function()
      local editor = world.with('shop', TEXT, { env = world.fresh_home() })
      for _, column in ipairs({ 0, 14, #'select 7; select :id;' - 1 }) do
        for _, leaves in ipairs({ 'secret<CR>', '<C-c>' }) do
          go(editor, column)
          editor:lua([[
            require('querent.async').go(function()
              require('querent.terminal').run({ 'sh', '-c', 'printf "Passphrase: "; read answer' }, { title = 'Unlock', close = true })
            end)
          ]])
          editor:sees('Passphrase: ')
          editor:keys(leaves)
          if leaves == '<C-c>' then
            editor:sees('This did not work')
            editor:keys('<CR>')
          end
          editor:sees_no('Passphrase: ')
          equal(place(editor), { 1, column, 'n' }, leaves)
        end
      end
      editor:command('Querent')
      editor:sees('▸ shop')
      editor:lua('vim.fn.search("shop")')
      vim.wait(60)
      local before = place(editor)
      editor:keys('/')
      editor:sees('Find in shop')
      editor:keys('x<Esc>')
      editor:sees_no('Find in shop')
      equal(place(editor), before)
    end,
  },
  {
    'the keys of DataGrip lead back to typing',
    function()
      local text = 'select 7; select * from customers;\nselect 1;\n'
      local editor = world.with('shop', text, { env = world.fresh_home() })
      editor:keys('j<CR>')
      has_run(editor, 'select 1')
      local column = #'select 7; select * from cust'
      editor:knows_the_table_at(0, column)
      go(editor, column, true)
      -- As a terminal with the keyboard protocol of kitty sends Cmd-E and Cmd-B.
      editor:keys('\27[101;9u')
      editor:sees('History')
      editor:keys('<Esc>')
      editor:sees_no('History')
      equal(place(editor), { 1, column, 'i' })
      editor:keys('\27[98;9u')
      editor:sees('▾ customers')
      vim.wait(200)
      equal(editor:lua('return vim.api.nvim_get_mode().mode'), 'n')
      editor:keys('q')
      editor:sees_no('▾ customers')
      equal(place(editor), { 1, column, 'i' })
      -- Behind a number there is no table, and nothing happens to the text.
      go(editor, 8, true)
      editor:keys('\27[98;9u')
      editor:sees('there is no table or view at the cursor')
      equal(place(editor), { 1, 8, 'i' })
      editor:keys('\27[101;9u')
      editor:sees('History')
      vim.wait(200)
      editor:keys('<CR>')
      editor:until_true('return vim.api.nvim_buf_line_count(0) > 2')
      equal(editor:lua('return vim.api.nvim_get_mode().mode:sub(1, 1)'), 'i')
      editor:keys('x')
      editor:until_true('return vim.api.nvim_get_current_line() == "xselect 1;"')
    end,
  },
  {
    'a pasted value loses the line break at its end and shows the others, and Ctrl-U empties a line',
    function()
      local editor = world.with('shop', 'select :a, 1;\n', { env = world.fresh_home() })
      local function field()
        for _, line in ipairs(editor:lines()) do
          local value = line:match('│ :a  (.-)%s*│')
          if value then
            return value
          end
        end
      end
      local function shows(value)
        vim.wait(5000, function()
          return field() == value
        end, 20)
        equal(field(), value)
      end
      editor:keys('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:sends('\27[200~Ada Lovelace\n\27[201~')
      shows('Ada Lovelace')
      editor:type('!')
      shows('Ada Lovelace!')
      editor:keys('<C-u>')
      shows('')
      editor:sends('\27[200~Ada\nLovelace\n\27[201~')
      shows('Ada↵Lovelace')
      editor:type('!<CR>')
      has_run(editor, "select 'Ada\nLovelace!', 1")
      editor:sees('1 row')
      editor:keys('gh')
      editor:sees('Type to search')
      editor:type('nothing')
      editor:sees('No statement has this in it.')
      editor:keys('<C-u>')
      editor:sees_no('No statement has this in it.')
      editor:sees('select \'Ada')
      -- Grey can't be read on the color of the chosen line.
      equal(editor:lua([[
        local group = vim.api.nvim_get_namespaces()['querent.float']
        for _, window in ipairs(vim.api.nvim_list_wins()) do
          if vim.api.nvim_win_get_config(window).relative ~= '' and vim.wo[window].cursorline then
            local marks = vim.api.nvim_buf_get_extmarks(vim.api.nvim_win_get_buf(window), group, 0, -1, { details = true })
            return vim.iter(marks):filter(function(mark) return mark[2] == 0 and mark[4].hl_group == 'QuerentDim' end):totable()
          end
        end
      ]]), {})
      editor:keys('<Esc>')
      editor:sees_no('Type to search')
      -- From a register too.
      editor:lua('vim.fn.setreg("a", "Grace\\n")')
      editor:keys('<CR>')
      editor:sees('Values for shop')
      vim.wait(400)
      editor:keys('<C-r>a')
      shows('Grace')
      editor:keys('<Esc>')
    end,
  },
}
