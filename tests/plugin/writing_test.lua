--- What helps while writing: completion, marks, keys.
local world = require('world')
local equal = world.equal

local function write(options)
  local editor = world.editor(vim.tbl_extend('keep', options or {}, { file = world.file('write.sql', '\n') }))
  editor:command('Querent connect shop')
  editor:sees('write.sql shop')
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
      editor:keys('<Tab><CR>')
      editor:sees('from customers')
      editor:keys(' c join orders o on ')
      editor:sees('o.customer_id = c.id')
      editor:keys('<Tab><CR>')
      editor:until_true([[return vim.api.nvim_get_current_line() == 'select * from customers c join orders o on o.customer_id = c.id']])
    end,
  },
  {
    'enter is a new line when nothing is chosen',
    function()
      local editor = write()
      editor:keys('iselect * from cust')
      editor:sees('customers')
      editor:keys('<CR>x')
      editor:until_true([[return vim.api.nvim_buf_get_lines(0, 0, 2, false)[1] == 'select * from cust']])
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
      editor:keys('K')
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
}
