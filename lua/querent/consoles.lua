--- A file for each connection in which to write SQL without thinking about files. It saves
--- itself and is still there after a restart. A connection can have more of them, with names:
---
---     shop.sql               the first one of `shop`
---     more/shop/cleanup.sql  another one, in a folder of its own because `shop.cleanup` can be a
---                            connection too
local config = require('querent.config')
local events = require('querent.events')
local keys = require('querent.keys')
local memory = require('querent.memory')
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

--- The same where nothing else names the connection: `console shop`, or `console shop cleanup`.
function M.full_title(file)
  local connection, name = M.connection_of(file)
  return ('console %s%s'):format(connection, name and ' ' .. name or '')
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

--- What somebody has typed as the name of a console, or nothing.
local function as_name(typed)
  local name = vim.trim(typed):gsub('%s+', '-')
  return name ~= '' and name or nil
end

--- Whether a file can have this name. Says why not.
local function is_fine(name)
  if not name:find('%S') or name:find('[/\\%c]') or name:find('^%.') or #name > 100 then
    util.warn('a name can\'t begin with a dot, have a slash, or have more than 100 letters')
    return false
  end
  return true
end

--- Lists the consoles of a connection, to open one. A name that none of them has makes a new one.
function M.choose(connection)
  local names = M.others(connection)
  local items = { { text = 'console', parts = { { 'console' }, { '  the first one', 'QuerentDim' } } } }
  local number = 2
  for _, name in ipairs(names) do
    local found = vim.uv.fs_stat(M.path(connection, name))
    table.insert(items, {
      text = name,
      parts = { { name }, { found and '  ' .. util.when(found.mtime.sec) or '', 'QuerentDim' } },
      name = name,
    })
  end
  while vim.list_contains(names, tostring(number)) do
    number = number + 1
  end
  require('querent.picker').pick({
    title = 'Consoles of ' .. connection,
    items = items,
    footer = 'Type a name for a new one, Enter opens it, Esc leaves',
    create = function(typed)
      local name = as_name(typed)
      for _, item in ipairs(items) do
        if name and item.text:lower() == name:lower() then
          return nil
        end
      end
      return {
        text = 'new',
        parts = { { '+ New console ' .. (name or tostring(number)), not name and 'QuerentDim' or nil } },
        name = name or tostring(number),
      }
    end,
  }, function(item)
    if item then
      M.open(connection, item.name)
    end
  end)
end

--- The buffer with a file, if there is one. `bufnr()` would take the name for a pattern.
local function buffer_of(path)
  for _, buffer in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_get_name(buffer) == path then
      return buffer
    end
  end
end

--- Opens a console in a window of the user's.
function M.open(connection, name)
  if name and not is_fine(name) then
    return
  end
  local path = M.path(connection, name)
  -- Statements can hold passwords, as in `create role`.
  vim.fn.mkdir(vim.fs.dirname(path), 'p', tonumber('700', 8))
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local known = buffer_of(path)
  if known and vim.api.nvim_buf_is_loaded(known) then
    vim.api.nvim_win_set_buf(window, known)
  else
    vim.cmd.edit({ path, magic = { file = false } })
  end
  events.emit('consoles')
  return vim.api.nvim_get_current_buf()
end

--- The consoles that are open, and the state of each file as this Neovim last knew it. `unsaved` are
--- those that couldn't be saved the last time.
local opened, seen, saved, unsaved = {}, {}, {}, {}

local function time_of(path)
  local found = vim.uv.fs_stat(path)
  return found and ('%d.%d.%d'):format(found.mtime.sec, found.mtime.nsec, found.size)
end

--- Lets only the user read a file, and makes it if it isn't there. Before Neovim writes the text:
--- rights that change later look to it like a change from outside, so it reads the file again, and
--- everything that is drawn into the text is gone.
local function make_private(path)
  local rights = tonumber('600', 8)
  local file = vim.uv.fs_open(path, 'a', rights)
  if file then
    vim.uv.fs_close(file)
    vim.uv.fs_chmod(path, rights)
  end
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
  pcall(vim.fn.mkdir, vim.fs.dirname(path), 'p', tonumber('700', 8))
  make_private(path)
  local is_typing = vim.startswith(vim.api.nvim_get_mode().mode, 'i')
  vim.v.errmsg = ''
  vim.api.nvim_buf_call(buffer, function()
    -- While somebody types, no plugin may format the text under their hands.
    vim.cmd((is_typing and 'noautocmd ' or '') .. 'silent! lockmarks write!')
  end)
  local problem = vim.bo[buffer].modified and vim.v.errmsg or ''
  seen[buffer] = time_of(path)
  if problem == '' then
    saved[buffer] = vim.b[buffer].changedtick
  elseif not unsaved[buffer] then
    -- The next change tries it again, so it is said once.
    util.warn(
      ('this console can\'t be saved, and its text is only in this Neovim: %s. `:w` tries it again'):format(problem)
    )
  end
  unsaved[buffer] = problem ~= '' or nil
end

--- Whether the last change of a buffer was that it was saved, which Neovim reports like a change of
--- the text.
function M.is_only_saved(buffer)
  return saved[buffer] == vim.b[buffer].changedtick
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
  -- Also while typing: with `Ctrl-J`, somebody can stay in insert mode for a long time, and the file
  -- has no swap file.
  vim.api.nvim_create_autocmd({ 'TextChanged', 'TextChangedI', 'TextChangedP', 'InsertLeave' }, {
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
    local key, typing = keys.first('sql', 'run'), keys.first('sql', 'run_typing')
    if is_empty and key and config.options.hints and vim.api.nvim_get_mode().mode ~= 'i' then
      hint = vim.api.nvim_buf_set_extmark(buffer, hints, 0, 0, {
        virt_text = {
          {
            ('i to write, Esc, then %s runs it'):format(key) .. (typing and (', or %s while typing'):format(typing) or ''),
            'QuerentDim',
          },
        },
        virt_text_pos = 'overlay',
      })
    end
  end
  show_hint()
  vim.api.nvim_create_autocmd({ 'TextChanged', 'InsertEnter', 'InsertLeave' }, {
    group = group,
    buffer = buffer,
    callback = vim.schedule_wrap(function()
      if vim.api.nvim_buf_is_loaded(buffer) then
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
      opened[buffer], seen[buffer], saved[buffer], unsaved[buffer] = nil, nil, nil, nil
    end,
  })
end

--- Saves the buffer now if it is a console, because something in it runs.
function M.keep(buffer)
  if opened[buffer] then
    M.save(buffer)
  end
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

--- Deletes a console with a name when its tab is closed and nothing is in it. Another Neovim can have
--- written into the file meanwhile, so that counts too.
function M.clean_up(buffer)
  local path = vim.api.nvim_buf_get_name(buffer)
  local _, name = M.connection_of(path)
  local text = table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, false))
  if name and not text:find('%S') and not (memory.read(path) or ''):find('%S') then
    vim.uv.fs_unlink(path)
    events.emit('consoles')
  end
end

--- Gives the file of a console another path, and its buffer too. Returns whether there is a file with
--- that path now. If that isn't possible, everything stays as it is and a message says why.
local function move(from, to)
  local buffer = buffer_of(from)
  if buffer then
    M.save(buffer)
  end
  if vim.uv.fs_stat(to) and not memory.is_same_file(from, to) then
    util.warn(('there is a console already in %s, so this one keeps its name'):format(vim.fn.fnamemodify(to, ':~')))
    return false
  end
  pcall(vim.fn.mkdir, vim.fs.dirname(to), 'p', tonumber('700', 8))
  local has_moved, problem = vim.uv.fs_rename(from, to)
  -- One that was never written has no file yet.
  if not has_moved and vim.uv.fs_stat(from) then
    util.warn(('the console keeps its name, because its file could not get another one: %s'):format(problem))
    return false
  end
  if buffer then
    vim.api.nvim_buf_set_name(buffer, to)
  end
  if not buffer or not vim.api.nvim_buf_is_loaded(buffer) then
    return has_moved == true
  elseif not has_moved then
    -- It was never written, or another Neovim has deleted it or given it another name. Then this can
    -- be the only text there is, and reading the file would empty it.
    seen[buffer] = nil
    vim.bo[buffer].modified = table.concat(vim.api.nvim_buf_get_lines(buffer, 0, -1, false)) ~= ''
    M.save(buffer)
    return vim.uv.fs_stat(to) ~= nil
  elseif not vim.bo[buffer].modified then
    -- Neovim takes a new name for another file and refuses to write to it. Text that couldn't be
    -- saved, because another Neovim has changed the file, stays as it is.
    vim.api.nvim_buf_call(buffer, function()
      vim.cmd('silent! edit!')
    end)
  end
  return true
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
    if move(from, to) then
      moved[from] = to
    end
  end
  vim.uv.fs_rmdir(folder_of(old))
  events.emit('consoles')
  return moved
end

--- Asks for another name of a console that has one.
function M.rename_one(connection, name)
  vim.ui.input({ prompt = ('New name for the console %s: '):format(name), default = name }, function(new)
    new = new and as_name(new)
    if not new or new == name or not is_fine(new) then
      return
    end
    move(M.path(connection, name), M.path(connection, new))
    events.emit('consoles')
    events.emit('sessions')
  end)
end

--- Deletes a console that has a name, after a question. Has to be called with `async.go`.
function M.remove(connection, name)
  local path = M.path(connection, name)
  local buffer = buffer_of(path)
  if buffer then
    M.save(buffer)
  end
  local text, has_changed = nil, false
  repeat
    has_changed = text ~= nil
    text = memory.read(path) or ''
    local count = #vim.split(text, '\n', { trimempty = true })
    local sure = require('querent.async').wait(function(done)
      require('querent.float').ask({
        title = ('Delete the console %s of %s'):format(name, connection),
        lines = {
          (has_changed and 'Another Neovim has just written into it. ' or '')
            .. ('This deletes its file with %s for good.'):format(util.many(count, 'line')),
        },
        choices = { { key = 'y', text = 'Yes, delete it', value = true } },
        no = 'Keep it',
      }, done)
    end)
    if not sure then
      return
    end
  until (memory.read(path) or '') == text
  local function delete()
    if (memory.read(path) or '') ~= text then
      util.warn(('the console %s has just been changed, so it is still there'):format(name))
    else
      vim.uv.fs_unlink(path)
    end
    events.emit('consoles')
  end
  if buffer and require('querent.buffers').state[buffer] then
    -- It can have an open transaction, about which this asks.
    require('querent.buffers').close(buffer, delete)
  else
    delete()
  end
end

return M
