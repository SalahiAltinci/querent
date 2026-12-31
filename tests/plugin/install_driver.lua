--- A Neovim of its own for one step of a test of installing, started by install_test.lua with
--- `nvim --clean --headless -l`. Its argument is a JSON file that says what to do. It prints what
--- Querent has said.
local wanted = vim.json.decode(table.concat(vim.fn.readfile(arg[1]), '\n'))

vim.opt.runtimepath:prepend(wanted.plugin)
vim.cmd.runtime('plugin/querent.lua')

local said = {}
vim.notify = function(message)
  table.insert(said, message)
end

if wanted.uname then
  vim.uv.os_uname = function()
    return wanted.uname
  end
end

local install = require('querent.install')
install.source = wanted.source
if wanted.program then
  require('querent').setup({ program = wanted.program })
end

--- The plugin changes on the disk while this Neovim has loaded it.
if wanted.then_release then
  assert(install.release())
  require('querent.release')
  vim.fn.writefile(vim.split(wanted.then_release, '\n'), wanted.plugin .. '/lua/querent/release.lua')
end

local function until_done()
  -- A real build, which one can try with this too, takes minutes.
  assert(vim.wait(wanted.minutes and wanted.minutes * 60000 or 60000, function()
    return not install.busy()
  end, 20), 'it does not end')
end

local function has_said(part)
  return vim.iter(said):any(function(message)
    return message:find(part, 1, true) ~= nil
  end)
end

if wanted.action == 'find' then
  local path, problem = require('querent.program').find()
  table.insert(said, path or problem)
elseif wanted.action == 'updated' then
  local data = { kind = 'update', path = wanted.plugin, spec = { name = 'querent' } }
  vim.api.nvim_exec_autocmds('PackChanged', { data = data })
  vim.wait(10000, function()
    return has_said('updated')
  end, 20)
elseif wanted.action == 'health' then
  vim.cmd('checkhealth querent')
  -- The last part of the report.
  vim.wait(60000, function()
    return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), '\n'):find('Keys') ~= nil
  end, 20)
  vim.list_extend(said, vim.api.nvim_buf_get_lines(0, 0, -1, false))
elseif wanted.action == 'cancel' then
  vim.cmd('Querent install')
  -- The server stops halfway, so the download is still there whenever this is seen.
  assert(vim.wait(60000, function()
    return vim.iter(vim.fn.glob(wanted.plugin .. '/bin/.install-*/*.tar.gz', true, true)):any(function(file)
      return vim.fn.getfsize(file) > 0
    end)
  end, 20), 'nothing arrives')
  vim.cmd('Querent install cancel')
  until_done()
else
  vim.cmd(wanted.action == 'build' and 'Querent build' or 'Querent install')
  until_done()
end
io.stdout:write(table.concat(said, '\n') .. '\n')
os.exit(0)
