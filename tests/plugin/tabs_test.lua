--- The tabs of the files.
local world = require('world')
local equal = world.equal

--- Opens files that all have a connection.
local function with_files(count, options)
  local editor = world.editor(options)
  for number = 1, count do
    local path = world.file(('tab%d.sql'):format(number), ('select %d;\n'):format(number))
    editor:command('edit ' .. path)
    editor:until_true('return vim.fn.expand("%:t") == ...', ('tab%d.sql'):format(number))
    local connection = number % 4 == 0 and 'live' or 'shop'
    editor:command('Querent connect ' .. connection)
    editor:until_true('return vim.b.querent == ...', connection)
  end
  return editor
end

local function bar(editor)
  return editor:lines()[1]
end

return {
  {
    'files are tabs that keys go through in place',
    function()
      local editor = with_files(3, { width = 120 })
      editor:command('vsplit')
      editor:command('vertical resize 100')
      editor:sees('1 tab1.sql shop  2 tab2.sql shop  3 tab3.sql shop ×')
      local windows = editor:lua('return #vim.api.nvim_list_wins()')
      editor:keys('L')
      editor:sees('1 tab1.sql shop ×')
      editor:keys('2gb')
      editor:sees('2 tab2.sql shop ×')
      editor:keys('H')
      editor:sees('1 tab1.sql shop ×')
      equal(editor:lua('return #vim.api.nvim_list_wins()'), windows)
      equal(editor:lua('return vim.o.tabline'), '')
    end,
  },
  {
    'the connection and the current tab are visible with many files at 80 columns',
    function()
      local editor = with_files(15, { width = 80 })
      for _, number in ipairs({ 1, 8, 15 }) do
        editor:keys(number .. 'gb')
        editor:until_true('return vim.fn.expand("%:t") == ...', ('tab%d.sql'):format(number))
        editor:sees(('%d tab%d ×'):format(number, number))
        local text = bar(editor)
        assert(vim.startswith(text, number == 8 and ' PRODUCTION live ' or ' shop '), text)
        assert(vim.api.nvim_strwidth(vim.trim(text)) <= 80, text)
        equal(text:find('›', 1, true) ~= nil, number < 15, text)
        equal(text:find('‹', 1, true) ~= nil, number > 1, text)
      end
    end,
  },
  {
    'a click goes to a tab and closes one',
    function()
      local editor = with_files(3, { before = 'vim.o.mouse = "a"' })
      editor:sees('3 tab3.sql shop ×')
      local function click(text, more)
        local at = bar(editor):find(text, 1, true)
        local column = vim.api.nvim_strwidth(bar(editor):sub(1, at - 1)) + 1 + (more or 0)
        vim.rpcrequest(editor.channel, 'nvim_input_mouse', 'left', 'press', '', 0, 0, column)
        vim.rpcrequest(editor.channel, 'nvim_input_mouse', 'left', 'release', '', 0, 0, column)
      end
      click('tab1.sql')
      editor:sees('1 tab1.sql shop ×')
      click('×', -1)
      editor:sees_no('tab1.sql')
      editor:sees('1 tab2.sql shop ×')
    end,
  },
  {
    'closing a tab asks about an open transaction and keeps the window',
    function()
      local editor = with_files(2)
      editor:keys('ibegin;<CR><Esc>')
      editor:keys('gg<CR>')
      editor:sees('transaction open')
      editor:keys('gX')
      editor:sees('has an open transaction on shop')
      editor:answers('<CR>')
      editor:sees('2 tab2.sql+ shop ×')
      editor:keys('gX')
      editor:sees('Roll back')
      editor:answers('r')
      editor:sees('changes that aren\'t saved')
      editor:answers('d')
      editor:sees('1 tab1.sql shop ×')
      equal(editor:lua('return #vim.api.nvim_list_bufs() > 0 and vim.fn.expand("%:t")'), 'tab1.sql')
    end,
  },
}
