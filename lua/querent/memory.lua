--- Remembers things on this computer: the connection of each file, outside of the file, which
--- connections are production databases, and lists that only grow, such as the history.
---
--- Several Neovims do this at the same time, and nothing here may take away what another one has
--- written. Everything is only for the user, because it can hold statements.
local M = {}

function M.folder()
  return vim.fn.stdpath('state') .. '/querent'
end

local function path(name)
  return ('%s/%s.json'):format(M.folder(), name)
end

--- A mode for files and one for folders that keep all others out.
local PRIVATE, PRIVATE_FOLDER = tonumber('600', 8), tonumber('700', 8)

local function make_folder(target)
  -- Fails when another Neovim makes it at the same moment. If it is still missing after that,
  -- writing the file says so.
  if not pcall(vim.fn.mkdir, vim.fs.dirname(target), 'p', PRIVATE_FOLDER) then
    pcall(vim.fn.mkdir, vim.fs.dirname(target), 'p', PRIVATE_FOLDER)
  end
end

--- Does something to a file while no other Neovim does. Whoever holds the lock needs a moment only,
--- so an old one is from a Neovim that has crashed. Returns false when it wasn't free.
local function locked(target, work)
  local lock = target .. '.lock'
  for _ = 1, 40 do
    local file = vim.uv.fs_open(lock, 'wx', PRIVATE)
    if file then
      vim.uv.fs_close(file)
      local ok, problem = pcall(work)
      vim.uv.fs_unlink(lock)
      if not ok then
        error(problem, 0)
      end
      return true
    end
    local found = vim.uv.fs_stat(lock)
    if found and os.time() - found.mtime.sec > 10 then
      vim.uv.fs_unlink(lock)
    elseif not found and not vim.uv.fs_stat(vim.fs.dirname(lock)) then
      return false
    else
      vim.uv.sleep(5)
    end
  end
  return false
end

--- Puts a whole file in the place of another in one step. Returns what went wrong.
function M.write(target, text)
  make_folder(target)
  local temporary = ('%s.%d'):format(target, vim.uv.os_getpid())
  local file, problem = vim.uv.fs_open(temporary, 'w', PRIVATE)
  if not file then
    return problem
  end
  local written, why = vim.uv.fs_write(file, text)
  vim.uv.fs_close(file)
  if written ~= #text then
    vim.uv.fs_unlink(temporary)
    return why or 'the disk is full'
  end
  local ok
  ok, problem = vim.uv.fs_rename(temporary, target)
  return not ok and problem or nil
end

--- A file as a text, or nothing.
function M.read(target, from)
  local file = vim.uv.fs_open(target, 'r', 0)
  if not file then
    return nil
  end
  local found = vim.uv.fs_fstat(file)
  local text = found and vim.uv.fs_read(file, math.max(0, found.size - (from or 0)), from or 0)
  vim.uv.fs_close(file)
  return text or nil
end

--- What was read last, with the state of the file then. Every file that Neovim opens is looked up.
local cache = {}

local function read(name)
  local found = vim.uv.fs_stat(path(name))
  if not found then
    return {}
  end
  local state = ('%d.%d.%d.%d'):format(found.ino, found.mtime.sec, found.mtime.nsec, found.size)
  if cache[name] and cache[name].state == state then
    return vim.deepcopy(cache[name].content)
  end
  local text = M.read(path(name))
  if not text then
    return {}
  end
  local ok, content = pcall(vim.json.decode, text)
  content = ok and type(content) == 'table' and content or {}
  cache[name] = { state = state, content = content }
  return vim.deepcopy(content)
end

--- Reads the file again each time, because another Neovim may have written to it, and replaces
--- it in one step.
local function change(name, work)
  local target = path(name)
  make_folder(target)
  local function replace()
    local files = read(name)
    work(files)
    local problem = M.write(target, vim.json.encode(next(files) and files or vim.empty_dict()))
    if problem then
      require('querent.util').warn(('can\'t remember this in %s: %s'):format(target, problem))
    end
  end
  if not locked(target, replace) then
    replace()
  end
end

function M.get(file)
  return read('files')[file]
end

function M.set(file, connection)
  if M.get(file) ~= connection then
    change('files', function(files)
      files[file] = connection
    end)
  end
end

--- After a connection got another name.
function M.rename(old, new)
  change('files', function(files)
    for file, connection in pairs(files) do
      if connection == old then
        files[file] = new
      end
    end
  end)
end

--- The rules of all connections when the key was last open: while it is locked nobody can read
--- them, and a production database should have its color from the start.
function M.rules()
  return read('connections')
end

function M.set_rules(rules)
  if not vim.deep_equal(read('connections'), rules) then
    change('connections', function(all)
      for name in pairs(all) do
        all[name] = nil
      end
      for name, its in pairs(rules) do
        all[name] = its
      end
    end)
  end
end

--- The names that a computer has had, as keys. `computer` tells it from others that share this folder.
function M.names_of(computer)
  return read('computers')[computer] or {}
end

function M.add_name(computer, name)
  change('computers', function(all)
    all[computer] = all[computer] or {}
    all[computer][name] = true
  end)
end

--- For which connections the user wants no history: `all`, or the names in `off`.
function M.history()
  local found = read('history')
  found.off = type(found.off) == 'table' and found.off or {}
  return found
end

function M.set_history(work)
  change('history', function(found)
    found.off = type(found.off) == 'table' and found.off or {}
    work(found)
    if not next(found.off) then
      found.off = nil
    end
  end)
end

-- Logs: files to which each Neovim adds lines, each a JSON object.
--
-- Adding is a single write at the end, which no other one can come between. Nothing rewrites a log
-- while others add to it. When it has enough lines, it gets another name and takes the place of the
-- one before, so whoever is writing at that moment still writes into a file that is read.

--- More than that begins the next file, whatever is in it.
local MOST_BYTES = 8 * 1024 * 1024

local function log_path(name)
  return ('%s/%s.jsonl'):format(M.folder(), name)
end

local function older(target)
  return target .. '.1'
end

--- How many lines each log has: up to which byte they were counted, in which file.
local counted = {}

--- Counts what is new in a log since the last time.
local function count(target)
  local found = vim.uv.fs_stat(target)
  if not found then
    counted[target] = nil
    return 0, 0
  end
  local known = counted[target]
  if not known or known.ino ~= found.ino or known.size > found.size then
    known = { ino = found.ino, size = 0, lines = 0 }
  end
  if known.size < found.size then
    local text = M.read(target, known.size) or ''
    local at = 0
    while true do
      at = text:find('\n', at + 1, true)
      if not at then
        break
      end
      known.lines = known.lines + 1
    end
    known.size = known.size + #text
  end
  counted[target] = known
  return known.lines, known.size
end

local tidying = {}

--- Begins the next file when there are enough lines. Later, so that nobody waits for it.
local function tidy_later(target, most)
  if tidying[target] then
    return
  end
  tidying[target] = true
  vim.defer_fn(function()
    tidying[target] = nil
    local function is_full()
      local lines, size = count(target)
      return lines >= most or size >= MOST_BYTES
    end
    if is_full() then
      locked(target, function()
        -- Another Neovim can have done it just now.
        if is_full() then
          vim.uv.fs_rename(target, older(target))
        end
      end)
    end
  end, 1000)
end

--- Adds a line to a log. At least the last `most` lines are kept, and at most twice as many.
--- Returns what went wrong.
function M.append(name, record, most)
  local target = log_path(name)
  local file, problem = vim.uv.fs_open(target, 'a', PRIVATE)
  if not file then
    make_folder(target)
    file, problem = vim.uv.fs_open(target, 'a', PRIVATE)
    if not file then
      return problem
    end
  end
  local found = vim.uv.fs_fstat(file)
  if found and found.mode % 64 ~= 0 then
    -- From a backup, for example.
    vim.uv.fs_fchmod(file, PRIVATE)
  end
  -- The line break comes first: if the line before has no end, it alone is damaged.
  local line = '\n' .. vim.json.encode(record)
  local written, why = vim.uv.fs_write(file, line)
  vim.uv.fs_close(file)
  tidy_later(target, most)
  return written ~= #line and (why or 'the disk is full') or nil
end

--- The lines of a log, the oldest first. Leaves out what can't be read.
function M.records(name)
  local target = log_path(name)
  local records = {}
  for _, file in ipairs({ older(target), target }) do
    for line in vim.gsplit(M.read(file) or '', '\n', { plain = true, trimempty = true }) do
      local ok, record = pcall(vim.json.decode, line)
      if ok and type(record) == 'table' then
        table.insert(records, record)
      end
    end
  end
  return records
end

--- The names of all logs in a folder, such as `history`.
function M.logs(folder)
  local names, seen = {}, {}
  for file in vim.fs.dir(M.folder() .. '/' .. folder) do
    local name = file:match('^(.+)%.jsonl$') or file:match('^(.+)%.jsonl%.1$')
    if name and not seen[name] then
      seen[name] = true
      table.insert(names, name)
    end
  end
  table.sort(names)
  return names
end

--- Does something under the lock, or without it when nobody gives it back.
local function insist(target, work)
  if not locked(target, work) then
    work()
  end
end

--- Under the lock, so that no other Neovim gives the file its older name in between.
function M.delete_log(name)
  local target = log_path(name)
  insist(target, function()
    vim.uv.fs_unlink(target)
    vim.uv.fs_unlink(older(target))
  end)
end

--- Whether two paths are one file, as `Shop` and `shop` are on most disks of a Mac.
function M.is_same_file(one, other)
  local first, second = vim.uv.fs_stat(one), vim.uv.fs_stat(other)
  return first ~= nil and second ~= nil and first.ino == second.ino and first.dev == second.dev
end

--- Gives a log another name. What is there already under that name stays. Returns what went wrong, and
--- then the old one is still there.
function M.rename_log(old, new)
  local from, to = log_path(old), log_path(new)
  local problem
  insist(from, function()
    for _, pair in ipairs({ { older(from), older(to) }, { from, to } }) do
      local source, target = pair[1], pair[2]
      if not vim.uv.fs_stat(target) or M.is_same_file(source, target) then
        vim.uv.fs_rename(source, target)
      else
        local text = M.read(source)
        local file, why = nil, nil
        if text then
          file, why = vim.uv.fs_open(target, 'a', PRIVATE)
        end
        if file then
          local written
          written, why = vim.uv.fs_write(file, '\n' .. text)
          vim.uv.fs_close(file)
          if written == #text + 1 then
            vim.uv.fs_unlink(source)
          else
            problem = why or 'the disk is full'
          end
        elseif text then
          problem = why
        end
      end
    end
  end)
  return problem
end

return M
