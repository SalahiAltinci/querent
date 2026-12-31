--- Querent: databases in Neovim. `:help querent` explains it.
local M = {}

--- Changes options. Nobody has to call this. `:help querent-options` lists them.
function M.setup(options)
  require('querent.config').set(options or {})
end

return M
