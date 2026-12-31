--- Runs the tests of the plugin: nvim --clean --headless -l tests/plugin/run.lua [part of a name]
---
--- Each test drives a Neovim of its own, in a terminal, as a person would: with keys, and by
--- looking at the screen. They share an engine and a database, which are gone at the end.
local root = vim.fs.normalize(vim.fn.fnamemodify(debug.getinfo(1, 'S').source:sub(2), ':p:h:h:h'))
package.path = root .. '/tests/plugin/?.lua;' .. root .. '/lua/?.lua;' .. package.path

local world = require('world')
local wanted = arg[1]
local failed, count = {}, 0

local finished, problem = xpcall(function()
  world.set_up(root)
  for _, name in ipairs({ 'parts', 'connections', 'running', 'results', 'tabs', 'writing' }) do
    for _, test in ipairs(require(name .. '_test')) do
      if not wanted or test[1]:find(wanted, 1, true) then
        count = count + 1
        local ok, message = xpcall(test[2], debug.traceback)
        if not ok then
          table.insert(failed, test[1])
          io.stdout:write(('\nFAILED: %s\n%s\n%s\n'):format(test[1], message, world.screens()))
        end
        world.close_all()
      end
    end
  end
end, debug.traceback)
world.tear_down()
if not finished then
  io.stdout:write(problem .. '\n')
  os.exit(1)
end
io.stdout:write(('plugin: %d tests, %d failed\n'):format(count, #failed))
os.exit(#failed == 0 and 0 or 1)
