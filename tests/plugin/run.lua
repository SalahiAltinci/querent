--- Runs the tests of the plugin: nvim --clean --headless -l tests/plugin/run.lua [part of a name]
---
--- `QUERENT_TEST_SKIP` leaves out the tests whose name has one of these parts, split by commas, for
--- a computer without all the database servers, as on GitHub.
---
--- Each test drives a Neovim of its own, in a terminal, as a person would: with keys, and by
--- looking at the screen. The files run side by side, each with an engine and a database of its
--- own, which are gone at the end.
local script = vim.fs.normalize(vim.fn.fnamemodify(debug.getinfo(1, 'S').source:sub(2), ':p'))
local root = vim.fs.dirname(vim.fs.dirname(vim.fs.dirname(script)))
package.path = root .. '/tests/plugin/?.lua;' .. root .. '/lua/?.lua;' .. package.path

local FILES = {
  'parts',
  'connections',
  'running',
  'orders',
  'questions',
  'lost',
  'results',
  'arranging',
  'editing',
  'saving',
  'record',
  'follow',
  'plan',
  'repeat',
  'tabs',
  'windows',
  'writing',
  'databases',
  'history',
  'reopening',
  'parameters',
  'typing',
  'install',
  'release',
  'format',
}

local skipped = vim.split(vim.env.QUERENT_TEST_SKIP or '', ',', { trimempty = true })

local function is_skipped(name)
  return vim.iter(skipped):any(function(part)
    return name:find(part, 1, true) ~= nil
  end)
end

--- Runs the tests of one file. Returns how many there were and how many have failed.
local function run(name, wanted)
  local world = require('world')
  local count, failed = 0, 0
  local finished, problem = xpcall(function()
    local tests = vim.tbl_filter(function(test)
      return not is_skipped(test[1]) and (not wanted or test[1]:find(wanted, 1, true) ~= nil)
    end, require(name .. '_test'))
    if #tests == 0 then
      return
    end
    world.set_up(root)
    -- Also when somebody ends the tests before they are over.
    vim.api.nvim_create_autocmd('VimLeavePre', { once = true, callback = world.tear_down })
    for _, test in ipairs(tests) do
      count = count + 1
      local ok, message = xpcall(test[2], debug.traceback)
      if not ok then
        failed = failed + 1
        io.stdout:write(('\nFAILED: %s\n%s\n%s\n'):format(test[1], message, world.screens()))
      end
      world.close_all()
      if world.stayed > 0 then
        failed = failed + (ok and 1 or 0)
        world.stayed = 0
        io.stdout:write(('\nFAILED: %s\na Neovim went on without its terminal and had to be ended\n'):format(test[1]))
      end
    end
  end, debug.traceback)
  world.tear_down()
  if not finished then
    io.stdout:write(('\nFAILED: %s\n%s\n'):format(name, problem))
    failed = failed + 1
  end
  return count, failed
end

if arg[1] == '--file' then
  local count, failed = run(arg[2], arg[3])
  io.stdout:write(('\nRESULT %d %d\n'):format(count, failed))
  os.exit(0)
end

local running, count, failed = {}, 0, 0
for _, name in ipairs(FILES) do
  local command = { vim.v.progpath, '--clean', '--headless', '-l', script, '--file', name, arg[1] }
  table.insert(running, { name = name, process = vim.system(command, { text = true }) })
end
vim.api.nvim_create_autocmd('VimLeavePre', {
  callback = function()
    for _, one in ipairs(running) do
      if not one.is_over then
        vim.uv.kill(one.process.pid, 'sigterm')
      end
    end
  end,
})
for _, one in ipairs(running) do
  local answer = one.process:wait()
  one.is_over = true
  local output = answer.stdout or ''
  local its_count, its_failed = output:match('RESULT (%d+) (%d+)')
  count = count + (tonumber(its_count) or 0)
  failed = failed + (tonumber(its_failed) or 1)
  if its_failed ~= '0' then
    io.stdout:write(('%s%s\n'):format(output, answer.stderr or ''))
  end
end
io.stdout:write(('plugin: %d tests, %d failed\n'):format(count, failed))
if #skipped > 0 then
  io.stdout:write(('left out: the tests with %s in their name\n'):format(table.concat(skipped, ', ')))
end
os.exit(failed == 0 and 0 or 1)
