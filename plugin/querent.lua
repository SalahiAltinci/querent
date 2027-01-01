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
    -- Neovim also takes `:Que`, and hands it over as it was typed.
    return require('querent.command').complete(typed, (line:gsub('^.-Q%a*', 'Querent', 1)))
  end,
})

-- Neovim wants a capital letter for the command of a plugin. `:que` is quicker to type, and it has no
-- command of this name itself.
if vim.fn.maparg('que', 'c', true) == '' then
  vim.keymap.set('ca', 'que', function()
    -- Only as the command itself, maybe with a range before it.
    local is_command = vim.fn.getcmdtype() == ':' and vim.fn.getcmdline():find("^[-+%d.,;$%%'<> ]*que$")
    return is_command and 'Querent' or 'que'
  end, { expr = true, desc = 'Querent: Short for `:Querent`' })
end

local group = vim.api.nvim_create_augroup('querent', {})

vim.api.nvim_create_autocmd('ColorScheme', {
  group = group,
  callback = function()
    require('querent.colors').set()
  end,
})
require('querent.colors').set()

-- An update changes the files, and the program has to follow.
vim.api.nvim_create_autocmd('PackChanged', {
  group = group,
  callback = function(event)
    local data = event.data
    local own = vim.uv.fs_realpath(require('querent.program').root)
    if data.kind == 'update' and vim.uv.fs_realpath(data.path) == own then
      vim.schedule(require('querent.install').updated)
    end
  end,
})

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
    if vim.bo[event.buf].buftype == '' then
      require('querent.format').attach(event.buf)
    end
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

-- `:mksession` writes down the windows of Querent, but only as empty buffers with these names. They
-- go away, and `:Querent` opens them again.
vim.api.nvim_create_autocmd('SessionLoadPost', {
  group = group,
  callback = function()
    local function is_empty_shell(buffer)
      return vim.api.nvim_buf_get_name(buffer):find('^querent://') ~= nil
        and vim.bo[buffer].buftype ~= 'nofile'
    end
    for _, window in ipairs(vim.api.nvim_list_wins()) do
      if is_empty_shell(vim.api.nvim_win_get_buf(window)) then
        local page = vim.api.nvim_win_get_tabpage(window)
        if #vim.api.nvim_tabpage_list_wins(page) > 1 then
          vim.api.nvim_win_close(window, true)
        else
          vim.api.nvim_win_set_buf(window, vim.api.nvim_create_buf(true, false))
        end
      end
    end
    for _, buffer in ipairs(vim.api.nvim_list_bufs()) do
      if is_empty_shell(buffer) then
        vim.api.nvim_buf_delete(buffer, { force = true })
      end
    end
  end,
})
