--- Finds the `querent` program.
local config = require('querent.config')

local M = {}

--- The folder of the plugin, which is the whole repository.
M.root = vim.fs.normalize(vim.fn.fnamemodify(debug.getinfo(1, 'S').source:sub(2), ':p:h:h:h'))

M.build = { 'cargo', 'build', '--release', '--locked', '--package', 'querent' }

--- The path, or nothing and what to do about it.
function M.find()
  local wanted = config.options.program
  if wanted then
    local path = vim.fn.exepath(vim.fn.expand(wanted))
    if path ~= '' then
      return path
    end
    return nil, ('the option `program` names `%s`, which is not a program'):format(wanted)
  end
  for _, place in ipairs({ 'querent', M.root .. '/target/release/querent' }) do
    local path = vim.fn.exepath(place)
    if path ~= '' then
      return path
    end
  end
  return nil,
    table.concat({
      'the program `querent` is missing. `:Querent build` builds it in the folder of the plugin.',
      'That takes some minutes and needs Rust, from https://rustup.rs.',
      'If you have the program already, put it on your PATH.',
    }, '\n')
end

return M
