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

--- Loads the rest for a file with SQL, and for one that has had a connection before.
local function opened(buffer, is_sql)
  if not vim.api.nvim_buf_is_valid(buffer) or vim.bo[buffer].buftype ~= '' then
    return
  end
  local name = vim.api.nvim_buf_get_name(buffer)
  if name == '' then
    return
  end
  local file = require('querent.util').real(name)
  if
    is_sql
    or require('querent.memory').get(file)
    or require('querent.consoles').connection_of(file)
  then
    require('querent.leave')
    require('querent.buffers').opened(buffer)
  end
end

vim.api.nvim_create_autocmd('FileType', {
  group = group,
  pattern = { 'sql', 'mysql', 'plsql' },
  callback = function(event)
    opened(event.buf, true)
  end,
})

vim.api.nvim_create_autocmd('BufReadPost', {
  group = group,
  callback = function(event)
    -- The type comes after this event, and is dealt with above.
    vim.schedule(function()
      if vim.api.nvim_buf_is_valid(event.buf) and not vim.b[event.buf].querent then
        opened(event.buf, false)
      end
    end)
  end,
})

-- `:mksession` writes down the windows of Querent, but nothing can be read from such a name. They
-- go away, and `:Querent` opens them again.
vim.api.nvim_create_autocmd('BufReadCmd', {
  group = group,
  pattern = 'querent://*',
  callback = function(event)
    vim.bo[event.buf].buftype = 'nofile'
    vim.bo[event.buf].bufhidden = 'wipe'
    vim.b[event.buf].querent_restored = true
  end,
})
vim.api.nvim_create_autocmd('SessionLoadPost', {
  group = group,
  callback = function()
    for _, window in ipairs(vim.api.nvim_list_wins()) do
      if vim.b[vim.api.nvim_win_get_buf(window)].querent_restored then
        local page = vim.api.nvim_win_get_tabpage(window)
        if #vim.api.nvim_tabpage_list_wins(page) > 1 then
          vim.api.nvim_win_close(window, true)
        else
          vim.api.nvim_win_set_buf(window, vim.api.nvim_create_buf(true, false))
        end
      end
    end
    for _, buffer in ipairs(vim.api.nvim_list_bufs()) do
      if vim.b[buffer].querent_restored then
        vim.api.nvim_buf_delete(buffer, { force = true })
      end
    end
  end,
})
