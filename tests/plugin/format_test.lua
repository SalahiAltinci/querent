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
  -- Neovim sets it when the language server has taken the buffer.
  editor:until_true([[return vim.bo.formatexpr ~= '']])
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
      wait_for(editor, with(FORMATTED, { '', 'select count(*) from orders;' }))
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
      wait_for(editor, with(vim.list_slice(BEFORE, 1, 3), { 'select count(*) from orders;' }))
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
        wait_for(editor, with(FORMATTED, { '', 'select count(*) from orders;' }))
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
}
