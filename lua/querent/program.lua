--- Finds the `querent` program.
local config = require('querent.config')

local M = {}

--- The folder of the plugin, which is the whole repository.
M.root = vim.fs.normalize(vim.fn.fnamemodify(debug.getinfo(1, 'S').source:sub(2), ':p:h:h:h'))

M.build = { 'cargo', 'build', '--release', '--locked', '--package', 'querent' }

--- Where `:Querent install` puts the program, and where `:Querent build` does.
M.installed = M.root .. '/bin/querent'
M.built = M.root .. '/target/release/querent'

--- The one of the two in the folder of the plugin that was made last: whoever has installed or
--- built again wants that one.
local function own()
  local newest, when
  for _, path in ipairs({ M.installed, M.built }) do
    local its = vim.fn.executable(path) == 1 and vim.uv.fs_stat(path)
    if its and (not when or its.mtime.sec > when) then
      newest, when = path, its.mtime.sec
    end
  end
  return newest
end

local function missing()
  local build = 'That takes some minutes and needs Rust, from https://rustup.rs.'
  local lines
  if require('querent.install').unavailable() then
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
  local path = vim.fn.exepath('querent')
  if path ~= '' then
    return path
  end
  path = own()
  if path then
    return path
  end
  return nil, missing()
end

return M
