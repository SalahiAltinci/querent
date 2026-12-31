--- Tells the windows that something they show has changed.
---
--- `connections`  the list of connections
--- `catalog`      the objects of a database, with the name of the connection
--- `sessions`     a transaction, a running statement, or the connection of a buffer
local M = {}

local listeners = {}

function M.on(event, listener)
  listeners[event] = listeners[event] or {}
  table.insert(listeners[event], listener)
end

function M.emit(event, ...)
  for _, listener in ipairs(listeners[event] or {}) do
    -- One window that can't show something must not stop what has happened for all others.
    local ok, problem = xpcall(listener, debug.traceback, ...)
    if not ok then
      vim.notify('Querent: ' .. problem, vim.log.levels.ERROR)
    end
  end
end

return M
