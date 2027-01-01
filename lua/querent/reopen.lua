--- The files with a connection that were open the last time, and those that were closed. Nothing
--- opens by itself: the list of connections offers them, and `gb` lists them.
---
--- Each Neovim writes a list of its own, `open/<start>-<process>.json`, so none can destroy that of
--- another one. A list is offered once its Neovim has ended, also when it has crashed. Whoever
--- reopens it takes it over.
local async = require('querent.async')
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
--- Tabs that were closed so short before the end, in nanoseconds, count as open. Whoever leaves with
--- `:quit` closes one after the other.
local JUST_NOW = 120 * 1000000000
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

-- The name of this computer

--- As a swap file has it: of a longer name only so many letters.
local function own_name()
  return vim.uv.os_gethostname():sub(1, 39)
end

local computer
if jit and jit.os == 'OSX' then
  -- Each network can give a Mac another name, so what tells it from others is a number that it keeps.
  -- Elsewhere names stay, and containers can share what should be unique.
  pcall(function()
    local ffi = require('ffi')
    ffi.cdef('int gethostuuid(unsigned char id[16], const void *wait);')
    local id, second = ffi.new('unsigned char[16]'), ffi.new('long[2]', 1, 0)
    if ffi.C.gethostuuid(id, second) == 0 then
      computer = vim.fn.sha256(table.concat({ ffi.string(id, 16):byte(1, 16) }, '.')):sub(1, 16)
    end
  end)
end

--- Writes down what this Mac is called now, for the time when it has another name.
local function keep_name()
  if computer and not memory.names_of(computer)[own_name()] then
    memory.add_name(computer, own_name())
  end
end

--- Whether a name in a swap file is one of this computer.
local function is_own(name)
  return name == own_name() or computer ~= nil and memory.names_of(computer)[name] == true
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
--- The tabs that were closed, the last one at the end.
local just_closed = {}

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
  if is_ending then
    local now = vim.uv.hrtime()
    for index = #just_closed, 1, -1 do
      local its = just_closed[index]
      local is_open = vim.iter(files):any(function(other)
        return other.file == its.file
      end)
      if now - its.closed < JUST_NOW and not is_open then
        local place = math.min(its.place, #files + 1)
        table.insert(files, place, {
          file = its.file,
          connection = its.connection,
          line = its.line,
          column = its.column,
        })
        current = current and current >= place and current + 1 or current
      end
    end
  end
  if #files == 0 then
    vim.uv.fs_unlink(mine)
    return
  end
  keep_name()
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

-- What a crash has left

--- Whether the file has the text of a swap file already, because somebody has restored it with
--- Neovim's own question and saved it. Another Neovim looks, because reading a swap file takes over a
--- buffer. If anything is odd, the answer is no. E308 only says that the file has been written since.
local function has_same_text(path, file)
  local look = [[lua
    local name = vim.uv.fs_realpath(vim.api.nvim_buf_get_name(0))
    local is_fine = vim.v.errmsg == '' or vim.v.errmsg:find('^E308') ~= nil
    local is_same = is_fine and not vim.bo.modified and name ~= nil and name == vim.uv.fs_realpath(%q)
    vim.cmd(is_same and '77cquit' or '1cquit')
  ]]
  look = look:format(file):gsub('\n%s*', ' ')
  local command = { vim.v.progpath, '-u', 'NONE', '-i', 'NONE', '-n', '--headless', '-r', path, '-c', look }
  local ok, answer = pcall(function()
    return vim.system(command, { text = true }):wait(5000)
  end)
  return ok and answer.code == 77
end

--- What the swap files say about some `files`, by file, each with a `path` to its swap file:
---
--- - `text`: has text that was never saved, with the `time` of the last change
--- - `running`: another Neovim of this computer has the file open
--- - `needless`: paths of those that a crash has left without any text that isn't in the file
---
--- The first two have the `host` when that is another computer. Nobody can know from here whether a
--- Neovim still runs there, so none of its swap files is ever deleted.
local function swaps(files)
  local wanted_files = {}
  for _, its in ipairs(files) do
    wanted_files[its.file] = true
  end
  local found = {}
  for _, path in ipairs(vim.fn.swapfilelist()) do
    local info = vim.fn.swapinfo(path)
    local file = type(info.fname) == 'string' and info.fname:gsub('^~[^/]*', vim.uv.os_homedir()) or ''
    file = file ~= '' and util.real(file) or file
    if not info.error and wanted_files[file] then
      local about = found[file] or { needless = {} }
      found[file] = about
      local host = not is_own(info.host) and info.host or nil
      local stat = vim.uv.fs_stat(path)
      local swap = { path = path, host = host, time = stat and stat.mtime.sec or info.mtime }
      if not host and info.pid ~= 0 or host and info.dirty == 0 then
        about.running = swap
      elseif not host and (info.dirty == 0 or has_same_text(path, file)) then
        table.insert(about.needless, path)
      else
        about.text = swap
      end
    end
  end
  return found
end

--- Says that a file is on the screen of another computer too, as far as anybody can know.
local function warn_of(file, swap)
  util.warn(('%s may be open on the computer %s too'):format(vim.fs.basename(file), swap.host))
end

--- Deletes swap files of a file that say nothing new. Neovim would ask about them each time.
local function tidy(paths)
  for _, path in ipairs(paths or {}) do
    -- Another Neovim can have taken it meanwhile.
    if vim.fn.swapinfo(path).pid == 0 then
      vim.uv.fs_unlink(path)
    end
  end
end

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

--- The connection of a file as it is now: another Neovim can have changed it, or taken it away.
local function connection_of(file)
  return consoles.connection_of(file) or memory.get(file)
end

--- `orders, report, console shop +2`
local function names_of(files)
  local names = {}
  for index = 1, math.min(#files, 3) do
    local file = files[index].file
    names[index] = consoles.connection_of(file) and consoles.full_title(file)
      or (vim.fs.basename(file):gsub('%.sql$', ''))
  end
  return table.concat(names, ', ') .. (#files > 3 and (' +%d'):format(#files - 3) or '')
end

--- Whether all files of a list are in another one.
local function is_part(files, others)
  local known = {}
  for _, its in ipairs(others) do
    known[its.file] = true
  end
  return vim.iter(files):all(function(its)
    return known[its.file] == true
  end)
end

--- How many tabs there are, or nothing when somebody has opened one that wasn't named when Neovim
--- began.
local function only_given()
  local given = {}
  for _, file in ipairs(vim.fn.argv(-1)) do
    given[util.real(file)] = true
  end
  local tabs = buffers().tabs()
  for _, buffer in ipairs(tabs) do
    if not given[buffers().state[buffer].file or ''] then
      return nil
    end
  end
  return #tabs
end

--- What can be reopened: lists with the `files` that are still there, and a `text` that names them.
--- Nothing once the user has opened a file, but for those that Neovim began with.
function M.offers()
  local count = only_given()
  if not count then
    return {}
  end
  local found = {}
  for _, list in ipairs(lists()) do
    if not list.is_running then
      local files = {}
      for index, its in ipairs(list.files) do
        its.connection = connection_of(its.file)
        if its.connection and vim.uv.fs_stat(its.file) then
          table.insert(files, its)
          if index == list.current then
            list.shown = #files
          end
        end
      end
      list.files = files
      if #files > count and (not found[1] or found[1].at - list.at < RECENT) then
        table.insert(found, list)
      end
    end
  end
  local offers = {}
  for index, list in ipairs(found) do
    -- A short visit to one file doesn't push away the list that has it too.
    local is_needless = false
    for number, other in ipairs(found) do
      local is_better = #other.files > #list.files or #other.files == #list.files and number < index
      is_needless = is_needless or is_better and is_part(list.files, other.files)
    end
    if not is_needless and #offers < (count > 0 and 1 or MOST_OFFERS) then
      local day = util.day(list.at)
      list.text = ('%s · %s'):format(names_of(list.files), day == 'today' and util.when(list.at) or day)
      table.insert(offers, list)
    end
  end
  return offers
end

--- Loads a file into a buffer that isn't on the screen yet. Returns the buffer, or nothing.
local function load(file)
  local was_there = vim.fn.bufexists(file) == 1
  local buffer = vim.fn.bufadd(file)
  if vim.api.nvim_buf_is_loaded(buffer) then
    return buffer
  elseif consoles.connection_of(file) then
    vim.bo[buffer].swapfile = false
  end
  -- What a swap file means was looked at before. Neovim would fill the screen with it.
  local messages = vim.o.shortmess
  vim.opt.shortmess:append('A')
  pcall(vim.fn.bufload, buffer)
  vim.o.shortmess = messages
  if vim.api.nvim_buf_is_loaded(buffer) then
    return buffer
  elseif not was_there then
    vim.api.nvim_buf_delete(buffer, {})
  end
end

local rescue

--- Opens the files of a list, in their order, and shows the one that was on the screen.
function M.open(list)
  if not vim.uv.fs_stat(list.path) then
    util.say('another Neovim has just reopened these files')
    return
  end
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local before = vim.api.nvim_win_get_buf(window)
  local left = swaps(list.files)
  local unsaved, elsewhere, shown = {}, {}, nil
  for index, its in ipairs(list.files) do
    local about = left[its.file] or {}
    local is_elsewhere = about.running and not about.running.host
    local swap = is_elsewhere and about.running or about.text
    local buffer = vim.fn.bufloaded(its.file) == 1 and vim.fn.bufadd(its.file) or nil
    if swap and not buffer then
      -- Neither is lost: both stay in the list of tabs.
      its.swap = swap
      table.insert(is_elsewhere and elsewhere or unsaved, its)
      memory.append('closed', {
        file = its.file,
        connection = its.connection,
        line = its.line,
        column = its.column,
        at = list.at,
      }, MOST_CLOSED)
    else
      tidy(about.needless)
      if about.running and not buffer then
        warn_of(its.file, about.running)
      end
      buffer = buffer or load(its.file)
      if buffer then
        vim.bo[buffer].buflisted = true
        if #vim.fn.win_findbuf(buffer) == 0 then
          wanted[buffer] = { its.line or 1, its.column or 0 }
        end
        if not buffers().state[buffer] then
          buffers().restore(buffer, its.connection)
        end
        shown = (index == list.shown or not shown) and buffer or shown
      end
    end
  end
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
  if #elsewhere > 0 then
    util.say(('%s: open in another Neovim, so not here'):format(names_of(elsewhere)))
  end
  async.go(function()
    for _, its in ipairs(unsaved) do
      rescue(its)
    end
  end)
end

--- Asks what becomes of a file for which a crash has left text that wasn't saved. Has to be called
--- with `async.go`.
function rescue(its)
  local name, host = vim.fs.basename(its.file), its.swap.host
  local choice = async.wait(function(done)
    require('querent.float').ask({
      title = 'Text that was not saved',
      lines = {
        ('%s has text that wasn\'t saved, from %s.'):format(name, util.when(its.swap.time)),
        host and ('It is from the computer %s, where the file may still be open.'):format(host)
          or 'Its Neovim has ended without saving it.',
      },
      choices = {
        { key = 'r', text = 'Restore it, and look at it before you save', value = 'restore' },
        host and { key = 'o', text = 'Open the file as it was saved. That text stays there', value = 'throw' }
          or { key = 't', text = 'Throw it away, and open the file as it was saved', value = 'throw' },
      },
      no = 'Later. The file stays in the list of tabs',
    }, done)
  end)
  if not choice then
    return
  end
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  if choice == 'throw' then
    if host then
      its.running = its.swap
    else
      vim.uv.fs_unlink(its.swap.path)
    end
    its.swap = nil
    M.open_closed(its)
    return
  end
  -- It takes the current buffer, whatever is in there.
  vim.api.nvim_win_set_buf(window, vim.api.nvim_create_buf(true, false))
  local ok, problem = pcall(vim.api.nvim_cmd, {
    cmd = 'recover',
    args = { vim.fn.fnameescape(its.swap.path) },
    mods = { silent = true },
  }, {})
  local buffer = vim.api.nvim_get_current_buf()
  if not ok or util.real(vim.api.nvim_buf_get_name(buffer)) ~= its.file then
    util.warn(('%s could not be restored: %s'):format(name, tostring(problem)))
    return
  end
  vim.bo[buffer].buflisted = true
  vim.bo[buffer].modified = true
  if vim.bo[buffer].filetype == '' then
    vim.bo[buffer].filetype = 'sql'
  end
  buffers().restore(buffer, its.connection)
  go_to(window, { its.line or 1, its.column or 0 })
  if not host then
    vim.api.nvim_create_autocmd('BufWritePost', {
      buffer = buffer,
      once = true,
      callback = function()
        -- Only now is it certain that nobody needs it any more.
        vim.uv.fs_unlink(its.swap.path)
      end,
    })
  end
  util.say(('this is the text of %s. `:w` saves it'):format(util.when(its.swap.time)))
end

-- Closed files

--- Notes that the tab of a file was closed.
function M.closed_now(file, connection, buffer)
  local place = vim.api.nvim_buf_is_valid(buffer) and position(buffer) or last[buffer] or { 1, 0 }
  local number = 1
  for index, other in ipairs(buffers().tabs()) do
    number = other == buffer and index or number
  end
  table.insert(just_closed, {
    file = file,
    connection = connection,
    line = place[1],
    column = place[2],
    place = number,
    closed = vim.uv.hrtime(),
  })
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
  local files, left = {}, swaps(sorted)
  for _, its in ipairs(sorted) do
    its.connection = connection_of(its.file)
    if its.connection and vim.uv.fs_stat(its.file) then
      local about = left[its.file] or {}
      local is_elsewhere = about.running and not about.running.host
      its.swap = not is_elsewhere and about.text or nil
      its.needless, its.running = about.needless, about.running
      table.insert(files, its)
      if #files == MOST_SHOWN then
        break
      end
    end
  end
  return files
end

--- Opens a closed file where the cursor was. Asks first if it has text that wasn't saved.
function M.open_closed(its)
  if its.swap then
    async.go(rescue, its)
    return
  end
  tidy(its.needless)
  local window = util.main_window()
  vim.api.nvim_set_current_win(window)
  local host = its.running and its.running.host
  local messages = vim.o.shortmess
  if host then
    -- Neovim's own question would say less.
    vim.opt.shortmess:append('A')
  end
  local ok, problem = pcall(vim.cmd.edit, { its.file, magic = { file = false } })
  vim.o.shortmess = messages
  if ok and host then
    warn_of(its.file, its.running)
  end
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
