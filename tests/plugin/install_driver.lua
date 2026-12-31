--- A Neovim of its own for one test of `:Querent install`, started by install_test.lua with
--- `nvim --clean --headless -l`. Its argument is a JSON file that says what to pretend. It runs
--- the command and prints what Querent has said.
local wanted = vim.json.decode(table.concat(vim.fn.readfile(arg[1]), '\n'))

vim.opt.runtimepath:prepend(wanted.plugin)
vim.cmd.runtime('plugin/querent.lua')

local said, done = {}, false
vim.notify = function(message, level)
  table.insert(said, message)
  done = done or level == vim.log.levels.WARN or message:find('installed querent') ~= nil
end

if wanted.uname then
  vim.uv.os_uname = function()
    return wanted.uname
  end
end

local install = require('querent.install')
install.source = wanted.source
install.release = wanted.release

if wanted.missing then
  local path, problem = require('querent.program').find()
  table.insert(said, path or problem)
else
  vim.cmd('Querent install')
  vim.wait(60000, function()
    return done
  end, 20)
end
io.stdout:write(table.concat(said, '\n') .. '\n')
os.exit(0)
