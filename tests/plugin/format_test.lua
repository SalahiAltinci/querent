--- Formatting, with Neovim's own keys and functions.
local world = require('world')
local equal = world.equal

local TEXT = table.concat({
  '-- what is open',
  "select o.id,o.price,c.name from orders o join customers c on c.id=o.customer_id where o.price<10 and c.name='Ada' order by o.id;",
  '',
  'select   count(*)',
  'from orders;',
  '',
}, '\n')

local FORMATTED = {
  '-- what is open',
  'select o.id, o.price, c.name',
  'from orders o',
  'join customers c on c.id = o.customer_id',
  "where o.price < 10 and c.name = 'Ada'",
  'order by o.id;',
}

local function open(options)
  local editor = world.with('shop', TEXT, options)
  -- For `vim.lsp.buf.format()`, the language server has to have taken the buffer.
  editor:until_true([[return #vim.lsp.get_clients({ bufnr = 0, method = 'textDocument/formatting' }) > 0]])
  return editor
end

local function lines(editor)
  return editor:lua('return vim.api.nvim_buf_get_lines(0, 0, -1, false)')
end

local function wait_for(editor, wanted)
  local found
  vim.wait(15000, function()
    found = lines(editor)
    return vim.deep_equal(found, wanted)
  end, 20)
  equal(found, wanted, 'lines')
end

local BEFORE = vim.split(vim.trim(TEXT), '\n')

local function with(first, last)
  return vim.list_extend(vim.deepcopy(first), last)
end

--- The word under the cursor.
local function word(editor)
  return editor:lua([[return vim.fn.expand('<cword>')]])
end

local function place(editor, row, text)
  editor:lua(
    [[local row, text = ...
    local line = vim.api.nvim_buf_get_lines(0, row - 1, row, false)[1]
    vim.api.nvim_win_set_cursor(0, { row, line:find(text, 1, true) - 1 })]],
    row,
    text
  )
end

--- Keys that a terminal can't send as bytes.
local function press(editor, keys)
  vim.rpcrequest(editor.channel, 'nvim_input', keys)
end

--- A Neovim with a file that has no connection, ready to format.
local function bare(text, options)
  local editor = world.editor(vim.tbl_extend('keep', options or {}, { file = world.file('bare.sql', text) }))
  editor:until_true([[return vim.fn.maparg('g=', 'n') ~= '']])
  return editor
end

--- A query that gets four lines at this width, with one of them indented.
local NARROW = 'select a from t where b = 1 and c = 2;\n'

local function indented(by)
  return { 'select a', 'from t', 'where b = 1', by .. 'and c = 2;' }
end

return {
  {
    'gq formats the statements of a paragraph, and one undo takes it back',
    function()
      local editor = open()
      editor:keys('2Ggqip')
      wait_for(editor, with(FORMATTED, { '', 'select   count(*)', 'from orders;' }))
      editor:keys('u')
      wait_for(editor, BEFORE)
      editor:keys('gggqG')
      wait_for(editor, with(FORMATTED, { '', 'select count(*)', 'from orders;' }))
      editor:keys('u')
      wait_for(editor, BEFORE)
    end,
  },
  {
    'a selection formats the whole of the statements that it touches',
    function()
      local editor = open()
      -- The second line of the second statement.
      editor:keys('5GVgq')
      wait_for(editor, with(vim.list_slice(BEFORE, 1, 3), { 'select count(*)', 'from orders;' }))
      editor:keys('u')
      wait_for(editor, BEFORE)
    end,
  },
  {
    'the whole file is formatted and the cursor stays at its word',
    function()
      local editor = open()
      for _, word in ipairs({ 'customer_id', 'Ada', 'order', 'price', 'from' }) do
        editor:lua(
          [[local word = ...
          vim.api.nvim_win_set_cursor(0, { 2, 0 })
          vim.fn.search('\\<' .. word .. '\\>', 'c')]],
          word
        )
        equal(editor:lua([[return vim.fn.expand('<cword>')]]), word)
        editor:lua('vim.lsp.buf.format()')
        wait_for(editor, with(FORMATTED, { '', 'select count(*)', 'from orders;' }))
        equal(editor:lua([[return vim.fn.expand('<cword>')]]), word, 'the word under the cursor')
        editor:keys('u')
        wait_for(editor, BEFORE)
      end
    end,
  },
  {
    'the width, the indentation and the case of keywords are those of the editor',
    function()
      local editor = open({ setup = { keyword_case = 'upper' } })
      editor:lua('vim.bo.textwidth, vim.bo.expandtab, vim.bo.shiftwidth = 30, true, 2')
      editor:keys('2Ggqq')
      wait_for(
        editor,
        with({
          '-- what is open',
          'SELECT o.id, o.price, c.name',
          'FROM orders o',
          'JOIN customers c',
          '  ON c.id = o.customer_id',
          'WHERE o.price < 10',
          "  AND c.name = 'Ada'",
          'ORDER BY o.id;',
        }, { '', 'select   count(*)', 'from orders;' })
      )
    end,
  },
  {
    'g= formats the statement under the cursor or the selected ones, and one u takes it back',
    function()
      local editor = open()
      place(editor, 2, 'join')
      editor:keys('g=')
      wait_for(editor, with(FORMATTED, { '', 'select   count(*)', 'from orders;' }))
      equal(word(editor), 'join', 'the word under the cursor')
      editor:keys('u')
      wait_for(editor, BEFORE)
      editor:keys('5GVg=')
      wait_for(editor, with(vim.list_slice(BEFORE, 1, 3), { 'select count(*)', 'from orders;' }))
      equal(editor:lua('return vim.fn.mode()'), 'n', 'the selection is left')
      editor:keys('u')
      wait_for(editor, BEFORE)
    end,
  },
  {
    ':Querent format formats the whole file or the lines of a range',
    function()
      local editor = open()
      place(editor, 2, 'customer_id')
      editor:command('Querent format')
      wait_for(editor, with(FORMATTED, { '', 'select count(*)', 'from orders;' }))
      equal(word(editor), 'customer_id', 'the word under the cursor')
      editor:keys('u')
      wait_for(editor, BEFORE)
      editor:command('4,5Querent format')
      wait_for(editor, with(vim.list_slice(BEFORE, 1, 3), { 'select count(*)', 'from orders;' }))
    end,
  },
  {
    'Cmd-Alt-L formats also while typing, and u takes back only that',
    function()
      local editor = open()
      editor:keys('Goselect    7    as    seven;')
      local typed = with(BEFORE, { 'select    7    as    seven;' })
      wait_for(editor, typed)
      press(editor, '<D-M-l>')
      wait_for(editor, with(BEFORE, { 'select 7 as seven;' }))
      equal(editor:lua('return vim.fn.mode()'), 'i', 'still typing')
      editor:keys(' -- ok<Esc>')
      wait_for(editor, with(BEFORE, { 'select 7 as seven; -- ok' }))
      -- First what was typed afterwards, then the formatting.
      editor:keys('u')
      wait_for(editor, with(BEFORE, { 'select 7 as seven;' }))
      editor:keys('u')
      wait_for(editor, typed)
    end,
  },
  {
    'Cmd-Alt-L as a terminal sends it formats, also while the list of completion is open',
    function()
      local editor = open()
      editor:keys('Goselect   *   from cust')
      editor:until_true('return vim.fn.pumvisible() == 1')
      -- With the keyboard protocol of kitty: `l` with Cmd and Alt.
      editor:keys('\27[108;11u')
      wait_for(editor, with(BEFORE, { 'select * from cust' }))
      equal(editor:lua('return vim.fn.mode()'), 'i', 'still typing')
      editor:keys('omers<Esc>')
      wait_for(editor, with(BEFORE, { 'select * from customers' }))

      -- A file without a connection has the same key.
      local other = bare('select   1;\n')
      other:keys('i')
      other:keys('\27[108;11u')
      wait_for(other, { 'select 1;' })
      equal(other:lua('return vim.fn.mode()'), 'i', 'still typing')
    end,
  },
  {
    'g? shows the keys, and a line says why something stays as it is',
    function()
      -- The list of keys is long.
      local text = 'grant select on orders to public;\nselect (1;\nselect   2;\n'
      local editor = world.with('shop', text, { width = 120, height = 50 })
      editor:keys('g?')
      editor:sees('Format the statement')
      editor:sees('g=')
      editor:sees('Cmd-Alt-L')
      editor:sees(':Querent format')
      editor:keys('q')
      editor:sees_no('Cmd-Alt-L')
      editor:keys('ggg=')
      editor:sees('not formatted: no layout for `grant`')
      editor:command('echo')
      editor:sees_no('not formatted')
      -- `gq` formats lines, so it names the line.
      editor:keys('gggqq')
      editor:sees('line 1 kept: no layout for `grant`')
      editor:command('Querent format')
      editor:sees('line 2 kept: There is no `)`')
      wait_for(editor, { 'grant select on orders to public;', 'select (1;', 'select 2;' })
    end,
  },
  {
    'a file without a connection is formatted with the same keys and with gq, without a server',
    function()
      local editor = bare('select   1;\n\nselect   2;\nselect   3;\n\nselect (1;\n', { width = 120 })
      editor:keys('ggg=')
      wait_for(editor, { 'select 1;', '', 'select   2;', 'select   3;', '', 'select (1;' })
      editor:keys('3Ggqq')
      wait_for(editor, { 'select 1;', '', 'select 2;', 'select   3;', '', 'select (1;' })
      editor:command('Querent format')
      wait_for(editor, { 'select 1;', '', 'select 2;', 'select 3;', '', 'select (1;' })
      editor:sees('line 6 kept: There is no `)` for this `(`. `gs` picks its database')
      equal(editor:lua('return #vim.lsp.get_clients({ bufnr = 0 })'), 0, 'language servers')
    end,
  },
  {
    '`.` does what `g=` has done, and a plain mistake is named before the hint',
    function()
      local editor = bare('select   1;\nselect   2;\nselec 3;\n', { width = 120 })
      editor:keys('ggg=')
      wait_for(editor, { 'select 1;', 'select   2;', 'selec 3;' })
      editor:keys('j.')
      wait_for(editor, { 'select 1;', 'select 2;', 'selec 3;' })
      editor:keys('j.')
      editor:sees('not formatted: `selec` begins no statement. Did you mean `select`? `gs` connects')
    end,
  },
  {
    'at 100 columns the hint is still whole, in fewer words',
    function()
      local editor = bare('select (1;\n', { width = 100 })
      editor:keys('ggg=')
      editor:sees('not formatted: There is no `)` for this `(`. `gs` connects')
    end,
  },
  {
    'at 80 columns the reason is whole',
    function()
      local editor = bare('delete\nfrom t -- old rows ---\nwhere id = 1;\n', { width = 80 })
      editor:keys('ggg=')
      editor:sees('not formatted: first line ends in `-`')
    end,
  },
  {
    'a formatprg or formatexpr of the user stays',
    function()
      local with_program = bare('select 1;\n', {
        before = [[vim.api.nvim_create_autocmd('FileType', { pattern = 'sql', callback = function()
          vim.bo.formatprg = 'cat'
        end })]],
      })
      equal(with_program:lua('return vim.bo.formatexpr'), '')
      local with_expression = bare('select 1;\n', { before = [[vim.o.formatexpr = 'v:lua.mine()']] })
      equal(with_expression:lua('return vim.bo.formatexpr'), 'v:lua.mine()')
      local plain = bare('select 1;\n')
      equal(plain:lua('return vim.bo.formatexpr'), "v:lua.require'querent.format'.expr()")
    end,
  },
  {
    'the indentation is four spaces unless somebody has chosen another',
    function()
      local function formats(text, options, wanted)
        local editor = bare(text, options)
        editor:lua('vim.bo.textwidth = 20')
        editor:keys('ggg=')
        wait_for(editor, wanted)
      end
      formats(NARROW, nil, indented('    '))
      formats(NARROW, { before = 'vim.o.expandtab = true vim.o.shiftwidth = 2' }, indented('  '))
      formats(NARROW, { before = 'vim.o.tabstop = 4 vim.o.shiftwidth = 4' }, indented('\t'))
      formats(NARROW .. '\nselect x\nfrom t\nwhere y\n  or z;\n', {
        before = 'vim.o.expandtab = true vim.o.shiftwidth = 8',
      }, with(indented('  '), { '', 'select x', 'from t', 'where y', '  or z;' }))
      vim.fn.mkdir(world.folder .. '/files/config', 'p')
      world.file('config/.editorconfig', 'root = true\n[*.sql]\nindent_style = space\nindent_size = 3\n')
      local editor = world.editor({ file = world.file('config/a.sql', NARROW) })
      editor:until_true([[return vim.fn.maparg('g=', 'n') ~= '']])
      editor:lua('vim.bo.textwidth = 20')
      editor:keys('ggg=')
      wait_for(editor, indented('   '))
      -- Neovim's own command asks the language server, which gets the same.
      local served = world.with('shop', NARROW)
      served:until_true([[return #vim.lsp.get_clients({ bufnr = 0, method = 'textDocument/formatting' }) > 0]])
      served:lua('vim.bo.textwidth = 20 vim.lsp.buf.format()')
      wait_for(served, indented('    '))
    end,
  },
  {
    'nothing moves while a statement of the file runs',
    function()
      local editor = world.with('shop', 'select pg_sleep(30);\nselect   1;\n', { width = 120 })
      editor:until_true([[return #vim.lsp.get_clients({ bufnr = 0, method = 'textDocument/formatting' }) > 0]])
      local before = { 'select pg_sleep(30);', 'select   1;' }
      editor:keys('gg<CR>')
      editor:sees('running')
      editor:keys('Gg=')
      editor:sees('still running')
      editor:keys('gqq')
      editor:command('Querent format')
      editor:lua('vim.lsp.buf.format()')
      wait_for(editor, before)
      editor:keys('<C-c>')
      editor:is_done()
      editor:keys('Gg=')
      wait_for(editor, { 'select pg_sleep(30);', 'select 1;' })
    end,
  },
  {
    'nothing moves while a question is open',
    function()
      local text = 'update   orders set price = 1 where id = 0;\n'
      local editor = world.with('live', text, { width = 120 })
      editor:until_true([[return #vim.lsp.get_clients({ bufnr = 0, method = 'textDocument/formatting' }) > 0]])
      editor:lua('_G.sql = vim.api.nvim_get_current_buf()')
      editor:keys('gg<CR>')
      editor:sees('PRODUCTION: live')
      editor:lua([[vim.api.nvim_buf_call(_G.sql, function()
        require('querent.format').command({ range = 0 })
        vim.lsp.buf.format({ bufnr = _G.sql })
      end)]])
      equal(editor:lua('return vim.api.nvim_buf_get_lines(_G.sql, 0, -1, false)'), { vim.trim(text) })
      editor:answers('n')
      editor:sees_no('PRODUCTION: live')
    end,
  },
  {
    'what became of statements stays with them when they get other lines',
    function()
      local editor = world.with('shop', 'select 1 as a, 2 as b;\nselect price from orders where nope = 1;\n', { width = 120 })
      local outcomes = [[local found = {}
        local marks = vim.api.nvim_create_namespace('querent.run')
        for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(0, marks, 0, -1, { details = true })) do
          if mark[4].virt_text then
            table.insert(found, vim.api.nvim_buf_get_lines(0, mark[2], mark[2] + 1, false)[1])
          end
        end
        return found]]
      local failed = [[local at = vim.diagnostic.get(0, { namespace = vim.api.nvim_create_namespace('querent.problems') })[1]
        return at and vim.api.nvim_buf_get_lines(0, at.lnum, at.lnum + 1, false)[1]:sub(at.col + 1)]]
      editor:keys('g<CR>')
      editor:sees('nope')
      editor:is_done()
      editor:until_true('return #(function() ' .. outcomes .. ' end)() == 2')
      editor:lua('vim.bo.textwidth = 20')
      editor:command('Querent format')
      wait_for(editor, {
        'select',
        '    1 as a,',
        '    2 as b;',
        'select price',
        'from orders',
        'where nope = 1;',
      })
      equal(editor:lua(outcomes), { '    2 as b;', 'where nope = 1;' })
      equal(editor:lua(failed), 'nope = 1;')
      -- An edit of the user still takes them away.
      editor:keys('ggA <Esc>')
      editor:until_true('return #(function() ' .. outcomes .. ' end)() == 0')
    end,
  },
  {
    'a file with a connection is formatted by the rules of its database, also right after opening',
    function()
      world.add_lines('mine', { 'kind = "sqlite"', ('database = "%s/files/mine.db"'):format(world.folder) })
      -- In SQLite a name can stand in backticks, which PostgreSQL wouldn't understand.
      local text = 'select   `a`,[b] from t where (x = 1;\nselect   `a`,[b] from t;\n'
      local editor = world.with('mine', text, { width = 120 })
      editor:keys('Gg=')
      wait_for(editor, { 'select   `a`,[b] from t where (x = 1;', 'select `a`, [b] from t;' })
      editor:keys('ggg=')
      editor:sees('not formatted: There is no `)`')
      -- The keys stay when the connection goes.
      editor:command('Querent disconnect')
      editor:until_true('return vim.b.querent == nil')
      editor:keys('ggg=')
      editor:sees('not formatted: There is no `)` for this `(`. `gs` picks its database')
    end,
  },
}
