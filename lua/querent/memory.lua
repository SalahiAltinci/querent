--- Remembers the connection of each file, on this computer and outside of the file.
local M = {}

local function path()
  return vim.fn.stdpath('state') .. '/querent/files.json'
end

local function read()
  local file = io.open(path(), 'r')
  if not file then
    return {}
  end
  local ok, files = pcall(vim.json.decode, file:read('*a'))
  file:close()
  return ok and type(files) == 'table' and files or {}
end

--- Reads the file again each time, because another Neovim may have written to it, and replaces
--- it in one step.
local function change(work)
  local files = read()
  work(files)
  local target = path()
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
  return read()[file]
end

function M.set(file, connection)
  if M.get(file) ~= connection then
    change(function(files)
      files[file] = connection
    end)
  end
end

--- After a connection got another name.
function M.rename(old, new)
  change(function(files)
    for file, connection in pairs(files) do
      if connection == old then
        files[file] = new
      end
    end
  end)
end

return M
