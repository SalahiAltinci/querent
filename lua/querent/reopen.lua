--- The files with a connection that were open the last time, and those that were closed. Nothing
--- opens by itself: the list of connections offers them, and `gb` lists them.
---
--- Each Neovim writes a list of its own, `open/<start>-<process>.json`, so none can destroy that of
--- another one. A list is offered once its Neovim has ended, also when it has crashed. Whoever
--- reopens it takes it over.
local consoles = require('querent.consoles')
local events = require('querent.events')
local memory = require('querent.memory')
local util = require('querent.util')

local M = {}

local PROCESS = vim.uv.os_getpid()

local function folder()
  return memory.folder() .. '/open'
end

local mine = ('%s/%d-%d.json'):format(folder(), os.time(), PROCESS)

--- Lists that are older are deleted.
local KEEP = 30 * 86400
--- Next to the newest list, only those that aren't much older are offered, and only a few.
local RECENT, MOST_OFFERS = 3 * 86400, 3
--- How many closed files are kept, and how many of them are shown.
local MOST_CLOSED, MOST_SHOWN = 300, 30

local function buffers()
  return require('querent.buffers')
end

-- Where the cursor is

--- Of buffers that were reopened and not shown yet.
local wanted = {}
--- Of buffers that are being closed.
local last = {}

--- Line and column, both as in `nvim_win_get_cursor`.
local function position(buffer)
  if wanted[buffer] then
    return wanted[buffer]
  end
  local window = vim.api.nvim_get_current_win()
  if vim.api.nvim_win_get_buf(window) ~= buffer then
    window = vim.fn.win_findbuf(buffer)[1]
  end
  if window then
    return vim.api.nvim_win_get_cursor(window)
  end
  local mark = vim.api.nvim_buf_is_loaded(buffer) and vim.api.nvim_buf_get_mark(buffer, '"')
  return mark and mark[1] > 0 and mark or last[buffer] or { 1, 0 }
end

local function go_to(window, place)
  local buffer = vim.api.nvim_win_get_buf(window)
  -- The file can be shorter now.
  local line = math.max(1, math.min(place[1], vim.api.nvim_buf_line_count(buffer)))
  vim.api.nvim_win_set_cursor(window, { line, math.max(0, place[2]) })
end

-- The list of this Neovim

--- The file on the screen, also when the cursor is in another window.
local function shown_buffer()
  local windows = vim.api.nvim_tabpage_list_wins(0)
  table.insert(windows, 1, vim.api.nvim_get_current_win())
  for _, window in ipairs(windows) do
    local buffer = vim.api.nvim_win_get_buf(window)
    if buffers().state[buffer] then
      return buffer
    end
  end
end

--- What was written last, without the positions.
local written = ''

local function save(is_ending)
  local files, names = {}, {}
  local shown, current = shown_buffer(), nil
  for _, buffer in ipairs(buffers().tabs()) do
    local state = buffers().state[buffer]
    if state and state.file then
      local place = position(buffer)
      table.insert(files, {
        file = state.file,
        connection = state.session.connection,
        line = place[1],
        column = place[2],
      })
      table.insert(names, state.file .. '\0' .. state.session.connection)
      if buffer == shown then
        current = #files
      end
    end
  end
  written = table.concat(names, '\n')
  if #files == 0 then
    vim.uv.fs_unlink(mine)
    return
  end
  memory.write(
    mine,
    vim.json.encode({ pid = PROCESS, at = os.time(), ended = is_ending or nil, current = current, files = files })
  )
end

local saving = false

--- Writes the list a moment later, once for everything that happens until then.
local function save_later()
  if saving then
    return
  end
  saving = true
  vim.defer_fn(function()
    if saving then
      saving = false
      save()
    end
  end, 300)
end

local group = vim.api.nvim_create_augroup('querent.reopen', {})

events.on('sessions', function()
  local names = {}
  for _, buffer in ipairs(buffers().tabs()) do
    local state = buffers().state[buffer]
    if state and state.file then
      table.insert(names, state.file .. '\0' .. state.session.connection)
    end
  end
  -- This also comes with each statement that runs.
  if table.concat(names, '\n') ~= written then
    save_later()
  end
end)

vim.api.nvim_create_autocmd({ 'BufLeave', 'BufUnload' }, {
  group = group,
  callback = function(event)
    if buffers().state[event.buf] then
      last[event.buf] = position(event.buf)
      save_later()
    end
  end,
})

vim.api.nvim_create_autocmd('BufWipeout', {
  group = group,
  callback = vim.schedule_wrap(function(event)
    last[event.buf], wanted[event.buf] = nil, nil
  end),
})

vim.api.nvim_create_autocmd('BufWinEnter', {
  group = group,
  callback = function(event)
    local place = wanted[event.buf]
    if place and vim.api.nvim_win_get_buf(0) == event.buf then
      wanted[event.buf] = nil
      go_to(0, place)
    end
  end,
})

vim.api.nvim_create_autocmd('FocusLost', {
  group = group,
  callback = function()
    if #buffers().tabs() > 0 then
      save_later()
    end
  end,
})

vim.api.nvim_create_autocmd('VimLeavePre', {
  group = group,
  callback = function()
    saving = false
    save(true)
  end,
})

-- The lists of others

--- Whether the Neovim that has written a list still runs. The number of a process can belong to
--- another program by now.
local function is_running(list)
  if list.ended or list.at < os.time() - vim.uv.uptime() then
    return false
  end
  local process = vim.api.nvim_get_proc(list.pid)
  local own = vim.api.nvim_get_proc(PROCESS)
  return process ~= nil and (own == nil or process.name == own.name)
end

--- All lists but the one of this Neovim, the newest first.
local function lists()
  local all = {}
  for name in vim.fs.dir(folder()) do
    local path = folder() .. '/' .. name
    local text = path ~= mine and name:find('%.json$') and memory.read(path)
    local ok, list = pcall(vim.json.decode, text or '')
    if
      ok
      and type(list) == 'table'
      and type(list.files) == 'table'
      and type(list.at) == 'number'
      and type(list.pid) == 'number'
    then
      list.path = path
      list.is_running = is_running(list)
      list.files = vim.tbl_filter(function(its)
        return type(its) == 'table' and type(its.file) == 'string' and type(its.connection) == 'string'
      end, list.files)
      if not list.is_running and os.time() - list.at > KEEP then
        vim.uv.fs_unlink(path)
      else
        table.insert(all, list)
      end
    end
  end
  table.sort(all, function(a, b)
    return a.at > b.at
  end)
  return all
end

--- What can be reopened: lists with the `files` that are still there, and a `text` that says which
--- day they are from.
function M.offers()
  local offers, seen = {}, {}
  for _, list in ipairs(lists()) do
    if not list.is_running and #offers < MOST_OFFERS then
      local files, is_new = {}, false
      for index, its in ipairs(list.files) do
        if vim.uv.fs_stat(its.file) then
          table.insert(files, its)
          is_new = is_new or not seen[its.file]
          if index == list.current then
            list.shown = #files
          end
        end
      end
      -- Nobody wants to choose between a list and a part of it.
      if is_new and (not offers[1] or offers[1].at - list.at < RECENT) then
        for _, its in ipairs(files) do
          seen[its.file] = true
        end
        list.files = files
        table.insert(offers, list)
      end
    end
  end
  for _, list in ipairs(offers) do
    local count = #list.files
    list.text = ('%d %s of %s%s'):format(
      count,
      count == 1 and 'file' or 'files',
      util.day(list.at),
      #offers > 1 and os.date(', %H:%M', list.at) or ''
    )
  end
  return offers
end

--- Opens the files of a list, in their order, and shows the one that was on the screen.
function M.open(list)
  if not vim.uv.fs_stat(list.path) then
    util.say('another Neovim has just reopened these files')
    return
  end
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local before = vim.api.nvim_win_get_buf(window)
  local skipped, shown = {}, nil
  -- Neovim would fill the screen for each file that another one has open, or that a crash has left
  -- behind. Such a file is left out, because it can have text that isn't saved.
  local messages = vim.o.shortmess
  vim.opt.shortmess:append('A')
  for index, its in ipairs(list.files) do
    local buffer = vim.fn.bufadd(its.file)
    if consoles.connection_of(its.file) then
      vim.bo[buffer].swapfile = false
    end
    pcall(vim.fn.bufload, buffer)
    -- The name of the second swap file for the same file ends differently.
    local swap = vim.api.nvim_buf_is_loaded(buffer) and vim.fn.swapname(buffer)
    if swap and (swap == '' or swap:find('%.swp$')) then
      vim.bo[buffer].buflisted = true
      wanted[buffer] = { its.line or 1, its.column or 0 }
      buffers().restore(buffer, its.connection)
      shown = (index == list.shown or not shown) and buffer or shown
    else
      vim.api.nvim_buf_delete(buffer, { force = true })
      table.insert(skipped, vim.fs.basename(its.file))
    end
  end
  vim.o.shortmess = messages
  if shown then
    buffers().show(shown, window)
    local is_blank = vim.api.nvim_buf_get_name(before) == ''
      and not vim.bo[before].modified
      and vim.bo[before].buftype == ''
      and #vim.fn.win_findbuf(before) == 0
    if is_blank then
      vim.api.nvim_buf_delete(before, {})
    end
  end
  save()
  vim.uv.fs_unlink(list.path)
  if #skipped > 0 then
    util.warn(
      ('%s was left out: another Neovim has it open, or has crashed with it. `:edit` asks what to do'):format(
        table.concat(skipped, ', ')
      )
    )
  end
end

-- Closed files

--- Notes that the tab of a file was closed.
function M.closed_now(file, connection, buffer)
  local place = vim.api.nvim_buf_is_valid(buffer) and position(buffer) or last[buffer] or { 1, 0 }
  memory.append('closed', {
    file = file,
    connection = connection,
    line = place[1],
    column = place[2],
    at = os.time(),
  }, MOST_CLOSED)
end

--- The files that were closed last, the newest first. Leaves out those that are gone, that have no
--- connection any more, or that are open here or in another Neovim.
function M.closed()
  local open, found = {}, {}
  for _, buffer in ipairs(buffers().tabs()) do
    open[buffers().state[buffer].file or ''] = true
  end
  local records = memory.records('closed')
  -- However long ago somebody has closed them.
  vim.list_extend(records, consoles.all_others())
  for _, list in ipairs(lists()) do
    for _, its in ipairs(list.files) do
      if list.is_running then
        open[its.file] = true
      else
        table.insert(records, vim.tbl_extend('force', its, { at = list.at }))
      end
    end
  end
  for _, its in ipairs(records) do
    if type(its.file) == 'string' and type(its.at) == 'number' and not open[its.file] then
      local known = found[its.file]
      if not known or known.at <= its.at then
        found[its.file] = its
      end
    end
  end
  local sorted = vim.tbl_values(found)
  table.sort(sorted, function(a, b)
    return a.at > b.at
  end)
  local files = {}
  for _, its in ipairs(sorted) do
    its.connection = consoles.connection_of(its.file) or memory.get(its.file)
    if its.connection and vim.uv.fs_stat(its.file) then
      table.insert(files, its)
      if #files == MOST_SHOWN then
        break
      end
    end
  end
  return files
end

--- Opens a closed file where the cursor was.
function M.open_closed(its)
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local ok, problem = pcall(vim.cmd.edit, { its.file, magic = { file = false } })
  if ok then
    go_to(window, { its.line or 1, its.column or 0 })
  else
    util.warn((tostring(problem):gsub('^.-Vim%(%a+%):', '')))
  end
end

--- After a connection got another name, and its consoles with it.
function M.rename(old, new, moved)
  for _, list in ipairs(lists()) do
    local changed = false
    for _, its in ipairs(list.files) do
      if its.connection == old then
        its.connection, its.file, changed = new, moved[its.file] or its.file, true
      end
    end
    -- The one that runs writes its own.
    if changed and not list.is_running then
      local path = list.path
      list.path, list.is_running = nil, nil
      memory.write(path, vim.json.encode(list))
    end
  end
  save_later()
end

return M
