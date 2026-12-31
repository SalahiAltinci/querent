if vim.g.loaded_querent then
  return
end
vim.g.loaded_querent = true

if vim.fn.has('nvim-0.12') == 0 then
  vim.notify('Querent: needs Neovim 0.12 or later', vim.log.levels.ERROR)
  return
end

vim.api.nvim_create_user_command('Querent', function(options)
  require('querent.command').run(options)
end, {
  nargs = '*',
  range = true,
  desc = 'Databases: connections, SQL and results',
  complete = function(typed, line)
    return require('querent.command').complete(typed, line:gsub('^.-Querent', 'Querent'))
  end,
})

local group = vim.api.nvim_create_augroup('querent', {})

vim.api.nvim_create_autocmd('ColorScheme', {
  group = group,
  callback = function()
    require('querent.colors').set()
  end,
})
require('querent.colors').set()

-- Loads the rest only for a file that has had a connection before.
vim.api.nvim_create_autocmd('FileType', {
  group = group,
  pattern = { 'sql', 'mysql', 'plsql' },
  callback = function(event)
    local name = vim.api.nvim_buf_get_name(event.buf)
    if name == '' or vim.bo[event.buf].buftype ~= '' then
      return
    end
    local file = require('querent.util').real(name)
    if
      package.loaded['querent.buffers']
      or require('querent.memory').get(file)
      or require('querent.consoles').connection_of(file)
    then
      require('querent.leave')
      require('querent.buffers').opened(event.buf)
    end
  end,
})
