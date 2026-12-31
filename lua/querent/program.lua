--- Finds the `querent` program.
local config = require('querent.config')

local M = {}

--- The folder of the plugin, which is the whole repository.
M.root = vim.fs.normalize(vim.fn.fnamemodify(debug.getinfo(1, 'S').source:sub(2), ':p:h:h:h'))

M.build = { 'cargo', 'build', '--release', '--locked', '--package', 'querent', '--target-dir', 'target' }

--- Where the program of the plugin is, from `:Querent install` or `:Querent build`.
M.installed = M.root .. '/bin/querent'
--- Where `cargo build` leaves it, also for somebody who has built it by hand.
M.built = M.root .. '/target/release/querent'

local function missing()
  local build = 'That takes some minutes and needs Rust, from https://rustup.rs.'
  local install = require('querent.install')
  local unavailable, newer = install.unavailable()
  local lines
  if newer then
    lines = { 'the program `querent` is missing.', unavailable .. '.', install.instead(true) }
  elseif unavailable then
    lines = { 'the program `querent` is missing. `:Querent build` builds it in the folder of the plugin.', build }
  else
    lines = {
      'the program `querent` is missing. `:Querent install` downloads it.',
      '`:Querent build` builds it in the folder of the plugin instead. ' .. build,
    }
  end
  table.insert(lines, 'If you have the program already, put it on your PATH.')
  return table.concat(lines, '\n')
end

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
  -- The one of the plugin first: it is what `install` and `build` renew.
  for _, place in ipairs({ M.installed, 'querent', M.built }) do
    local path = vim.fn.exepath(place)
    if path ~= '' then
      return path
    end
  end
  return nil, missing()
end

return M
