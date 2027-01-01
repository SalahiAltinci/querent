--- Lets code wait for the engine without blocking the editor and without a chain of callbacks.
local M = {}

--- Runs a function that may call `M.wait`.
function M.go(work, ...)
  local thread = coroutine.create(work)
  local function step(...)
    local ok, start = coroutine.resume(thread, ...)
    if not ok then
      vim.notify('Querent: ' .. debug.traceback(thread, start), vim.log.levels.ERROR)
    elseif coroutine.status(thread) ~= 'dead' then
      local called = false
      start(function(...)
        if not called then
          called = true
          step(...)
        end
      end)
    end
  end
  step(...)
end

--- A function that runs `work` in this way.
function M.starts(work)
  return function(...)
    M.go(work, ...)
  end
end

--- `start` gets a function and calls it once with what `wait` then returns.
function M.wait(start)
  return coroutine.yield(start)
end

function M.sleep(milliseconds)
  M.wait(function(done)
    vim.defer_fn(done, milliseconds)
  end)
end

return M
