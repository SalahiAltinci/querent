--- A file for each connection in which to write SQL without thinking about files. It saves
--- itself and is still there after a restart. A connection can have more of them, with names:
---
---     shop.sql               the first one of `shop`
---     more/shop/cleanup.sql  another one, in a folder of its own because `shop.cleanup` can be a
---                            connection too
local config = require('querent.config')
local keys = require('querent.keys')
local util = require('querent.util')

local M = {}

local hints = vim.api.nvim_create_namespace('querent.consoles')

local function folder()
  return util.real(vim.fn.stdpath('data') .. '/querent/consoles')
end

--- Where the others of a connection are.
local function folder_of(connection)
  return ('%s/more/%s'):format(folder(), connection)
end

--- Without a name, the first one.
function M.path(connection, name)
  return name and ('%s/%s.sql'):format(folder_of(connection), name) or ('%s/%s.sql'):format(folder(), connection)
end

--- The connection whose console this file is, and the name of the console if it has one.
function M.connection_of(file)
  local name = file:match('([^/]+)%.sql$')
  if not name then
    return nil
  end
  local inside, own = vim.fs.dirname(util.real(file)), folder()
  if inside == own then
    return name
  elseif vim.fs.dirname(inside) == own .. '/more' then
    return vim.fs.basename(inside), name
  end
end

--- What to call the file of a console: `console`, or `console cleanup`.
function M.title(file)
  local _, name = M.connection_of(file)
  return name and 'console ' .. name or 'console'
end

--- The names of the other consoles of a connection.
function M.others(connection)
  local names = {}
  for file in vim.fs.dir(folder_of(connection)) do
    table.insert(names, file:match('^(.+)%.sql$'))
  end
  table.sort(names)
  return names
end

--- All consoles with a name, as `file`, `connection` and the time of the last change, `at`.
function M.all_others()
  local all = {}
  for connection in vim.fs.dir(folder() .. '/more') do
    for _, name in ipairs(M.others(connection)) do
      local file = M.path(connection, name)
      local found = vim.uv.fs_stat(file)
      if found then
        table.insert(all, { file = file, connection = connection, at = found.mtime.sec })
      end
    end
  end
  return all
end

--- Asks for a name and opens a new console, or the one that has this name already.
function M.add(connection)
  local taken, number = {}, 2
  for _, name in ipairs(M.others(connection)) do
    taken[name] = true
  end
  while taken[tostring(number)] do
    number = number + 1
  end
  vim.ui.input({
    prompt = ('Name of another console for %s: '):format(connection),
    default = tostring(number),
  }, function(name)
    name = name and vim.trim(name):gsub('%s+', '-')
    if name and name ~= '' then
      M.open(connection, name)
    end
  end)
end

--- Opens a console in a window of the user's.
function M.open(connection, name)
  if name and (name:find('[/\\%c]') or name:find('^%.') or #name > 100) then
    util.warn('a name can\'t begin with a dot, have a slash, or have more than 100 letters')
    return
  end
  local path = M.path(connection, name)
  -- Statements can hold passwords, as in `create role`.
  vim.fn.mkdir(vim.fs.dirname(path), 'p', tonumber('700', 8))
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local known = vim.fn.bufnr(path)
  if known ~= -1 and vim.api.nvim_buf_is_loaded(known) then
    vim.api.nvim_win_set_buf(window, known)
  else
    vim.cmd.edit({ path, magic = { file = false } })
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

--- Deletes a console with a name when its tab is closed and nothing is in it.
function M.clean_up(buffer)
  local path = vim.api.nvim_buf_get_name(buffer)
  local _, name = M.connection_of(path)
  if name and not table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, false)):find('%S') then
    vim.uv.fs_unlink(path)
  end
end

--- Moves the consoles after their connection got another name. Returns the new path for each old one.
function M.rename(old, new)
  local names, moved = M.others(old), {}
  -- Those that were never written have no file yet.
  for buffer in pairs(opened) do
    local connection, name = M.connection_of(vim.api.nvim_buf_get_name(buffer))
    if connection == old and name and not vim.list_contains(names, name) then
      table.insert(names, name)
    end
  end
  -- The first one has no name.
  for index = 0, #names do
    local from, to = M.path(old, names[index]), M.path(new, names[index])
    local buffer = vim.fn.bufnr(from)
    if buffer ~= -1 then
      M.save(buffer)
    end
    if not vim.uv.fs_stat(to) then
      vim.fn.mkdir(vim.fs.dirname(to), 'p', tonumber('700', 8))
      local has_moved = vim.uv.fs_rename(from, to)
      if has_moved then
        moved[from] = to
      end
      if buffer ~= -1 then
        vim.api.nvim_buf_set_name(buffer, to)
        -- Neovim takes a new name for another file and refuses to write to it. Text that couldn't be
        -- saved, because another Neovim has changed the file, stays as it is.
        if not vim.bo[buffer].modified then
          vim.api.nvim_buf_call(buffer, function()
            vim.cmd('silent! edit!')
          end)
        end
      end
    end
  end
  vim.uv.fs_rmdir(folder_of(old))
  return moved
end

return M
