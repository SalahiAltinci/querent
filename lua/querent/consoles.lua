--- A file for each connection in which to write SQL without thinking about files. It saves
--- itself and is still there after a restart.
local config = require('querent.config')
local keys = require('querent.keys')
local util = require('querent.util')

local M = {}

local hints = vim.api.nvim_create_namespace('querent.consoles')

local function folder()
  return util.real(vim.fn.stdpath('data') .. '/querent/consoles')
end

function M.path(connection)
  return ('%s/%s.sql'):format(folder(), connection)
end

--- The connection whose console this file is.
function M.connection_of(file)
  local inside = vim.fs.dirname(util.real(file)) == folder()
  return inside and file:match('([^/]+)%.sql$') or nil
end

--- Opens the console in a window of the user's.
function M.open(connection)
  local path = M.path(connection)
  -- Statements can hold passwords, as in `create role`.
  vim.fn.mkdir(vim.fs.dirname(path), 'p', tonumber('700', 8))
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local known = vim.fn.bufnr(path)
  if known ~= -1 and vim.api.nvim_buf_is_loaded(known) then
    vim.api.nvim_win_set_buf(window, known)
  else
    vim.cmd.edit({ vim.fn.fnameescape(path), magic = { file = false } })
  end
  return vim.api.nvim_get_current_buf()
end

--- The consoles that are open, and the state of each file as this Neovim last knew it.
local opened, seen = {}, {}

local function time_of(path)
  local found = vim.uv.fs_stat(path)
  return found and ('%d.%d.%d'):format(found.mtime.sec, found.mtime.nsec, found.size)
end

--- Writes the text without a word, unless another Neovim has written its own in between.
function M.save(buffer)
  if not vim.api.nvim_buf_is_loaded(buffer) or not vim.bo[buffer].modified then
    return
  end
  local path = vim.api.nvim_buf_get_name(buffer)
  if seen[buffer] ~= time_of(path) then
    if seen[buffer] ~= 'other' then
      seen[buffer] = 'other'
      util.warn(
        'another Neovim has changed this console. `:e!` shows its text, `:w!` keeps yours'
      )
    end
    return
  end
  vim.fn.mkdir(vim.fs.dirname(path), 'p', tonumber('700', 8))
  vim.api.nvim_buf_call(buffer, function()
    vim.cmd('silent! lockmarks write!')
  end)
  vim.uv.fs_chmod(path, tonumber('600', 8))
  seen[buffer] = time_of(path)
end

local group = vim.api.nvim_create_augroup('querent.consoles', {})

--- Called for a buffer with the file of a console.
function M.set_up(buffer)
  -- Another Neovim may have it open too, which is nothing to warn about.
  vim.bo[buffer].swapfile = false
  vim.bo[buffer].autoread = true
  opened[buffer] = true
  seen[buffer] = time_of(vim.api.nvim_buf_get_name(buffer))
  vim.api.nvim_clear_autocmds({ group = group, buffer = buffer })
  local later = assert(vim.uv.new_timer())
  local function save()
    M.save(buffer)
  end
  vim.api.nvim_create_autocmd({ 'TextChanged', 'InsertLeave' }, {
    group = group,
    buffer = buffer,
    callback = function()
      later:start(500, 0, vim.schedule_wrap(save))
    end,
  })
  vim.api.nvim_create_autocmd({ 'BufLeave', 'FocusLost' }, { group = group, buffer = buffer, callback = save })
  vim.api.nvim_create_autocmd({ 'BufWritePost', 'BufReadPost' }, {
    group = group,
    buffer = buffer,
    callback = function()
      seen[buffer] = time_of(vim.api.nvim_buf_get_name(buffer))
    end,
  })
  local hint
  local function show_hint()
    if hint then
      vim.api.nvim_buf_del_extmark(buffer, hints, hint)
      hint = nil
    end
    local is_empty = vim.api.nvim_buf_line_count(buffer) == 1
      and vim.api.nvim_buf_get_lines(buffer, 0, 1, false)[1] == ''
    local key = keys.first('sql', 'run')
    if is_empty and key and config.options.hints and vim.api.nvim_get_mode().mode ~= 'i' then
      hint = vim.api.nvim_buf_set_extmark(buffer, hints, 0, 0, {
        virt_text = { { ('i to write, Esc, then %s runs it'):format(key), 'QuerentDim' } },
        virt_text_pos = 'overlay',
      })
    end
  end
  show_hint()
  vim.api.nvim_create_autocmd({ 'TextChanged', 'InsertEnter', 'InsertLeave' }, {
    group = group,
    buffer = buffer,
    callback = vim.schedule_wrap(function()
      if vim.api.nvim_buf_is_valid(buffer) then
        show_hint()
      end
    end),
  })
  vim.api.nvim_create_autocmd('BufEnter', {
    group = group,
    buffer = buffer,
    callback = function()
      vim.cmd('silent! checktime ' .. buffer)
    end,
  })
  vim.api.nvim_create_autocmd('BufWipeout', {
    group = group,
    buffer = buffer,
    callback = function()
      later:close()
      opened[buffer], seen[buffer] = nil, nil
    end,
  })
end

--- Before Neovim looks for text that isn't saved.
vim.api.nvim_create_autocmd('QuitPre', {
  group = group,
  callback = function()
    for buffer in pairs(opened) do
      M.save(buffer)
    end
  end,
})

--- Moves the console after its connection got another name.
function M.rename(old, new)
  local from, to = M.path(old), M.path(new)
  local buffer = vim.fn.bufnr(from)
  if buffer ~= -1 then
    M.save(buffer)
  end
  if not vim.uv.fs_stat(from) or vim.uv.fs_stat(to) then
    return
  end
  vim.uv.fs_rename(from, to)
  if buffer ~= -1 then
    vim.api.nvim_buf_set_name(buffer, to)
    -- Neovim takes a new name for another file and refuses to write to it.
    vim.api.nvim_buf_call(buffer, function()
      vim.cmd('silent! edit!')
    end)
  end
end

return M
