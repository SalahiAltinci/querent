--- Remembers things on this computer: the connection of each file, outside of the file, and which
--- connections are production databases.
local M = {}

local function path(name)
  return ('%s/querent/%s.json'):format(vim.fn.stdpath('state'), name)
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
  local file = io.open(path(name), 'r')
  if not file then
    return {}
  end
  local ok, content = pcall(vim.json.decode, file:read('*a'))
  file:close()
  content = ok and type(content) == 'table' and content or {}
  cache[name] = { state = state, content = content }
  return vim.deepcopy(content)
end

--- Reads the file again each time, because another Neovim may have written to it, and replaces
--- it in one step.
local function change(name, work)
  local files = read(name)
  work(files)
  local target = path(name)
  vim.fn.mkdir(vim.fs.dirname(target), 'p', tonumber('700', 8))
  local temporary = ('%s.%d'):format(target, vim.uv.os_getpid())
  local file, problem = io.open(temporary, 'w')
  if not file then
    require('querent.util').warn('can\'t remember the connection of this file: ' .. problem)
    return
  end
  file:write(vim.json.encode(next(files) and files or vim.empty_dict()))
  file:close()
  vim.uv.fs_rename(temporary, target)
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

return M
