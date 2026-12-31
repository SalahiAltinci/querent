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
    listener(...)
  end
end

return M
