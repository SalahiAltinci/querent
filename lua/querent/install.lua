--- `:Querent install`: fetches the finished program that belongs to this version of the plugin,
--- and keeps it in the folder `bin` of the plugin. See "Packages" in docs/design.md.
local async = require('querent.async')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

--- Where the releases are. Another place only for tests.
M.source = 'https://github.com/SalahiAltinci/querent/releases/download'
M.release = require('querent.release')

local TARGETS = {
  Darwin = { arm64 = 'aarch64-apple-darwin', x86_64 = 'x86_64-apple-darwin' },
  Linux = { aarch64 = 'aarch64-unknown-linux-musl', x86_64 = 'x86_64-unknown-linux-musl' },
}

--- What a package holds. The program comes last, because it is what counts as installed.
local FILES = { 'LICENSE', 'THIRD-PARTY-LICENSES.txt', 'RUST-LIBRARY-LICENSES.html', 'querent' }

local running = false

local function system()
  local its = vim.uv.os_uname()
  return (TARGETS[its.sysname] or {})[its.machine], ('%s on %s'):format(its.sysname, its.machine)
end

--- Why there is nothing to download for this plugin on this computer, or nothing if there is.
function M.unavailable()
  local release = M.release
  if not release.version then
    return 'there is no release with finished programs yet'
  end
  local needed = require('querent.client').REQUESTS
  if release.requests < needed then
    return ('this version of the plugin is newer than the last release, %s, whose program is too old for it'):format(
      release.version
    )
  end
  local target, name = system()
  if not target or not release.sums[target] then
    return ('there is no finished program for %s'):format(name)
  end
end

--- The command that prints the SHA-256 sum of a file.
local function summer()
  if vim.fn.executable('sha256sum') == 1 then
    return { 'sha256sum' }
  elseif vim.fn.executable('shasum') == 1 then
    return { 'shasum', '-a', '256' }
  end
end

--- Runs a program and waits for it. Never fails: what can't be started has the code -1.
local function run(command)
  return async.wait(function(done)
    local started, problem = pcall(vim.system, command, { text = true }, vim.schedule_wrap(done))
    if not started then
      done({ code = -1, stdout = '', stderr = tostring(problem) })
    end
  end)
end

local function download(url, file)
  return run({
    'curl',
    -- First, or it reads the user's `.curlrc`, which can change where the file goes.
    '-q',
    '--fail',
    '--silent',
    '--show-error',
    '--location',
    '--proto',
    '=https',
    '--proto-redir',
    '=https',
    '--tlsv1.2',
    '--connect-timeout',
    '30',
    -- Slow is fine, but not a connection on which nothing comes any more.
    '--speed-limit',
    '1',
    '--speed-time',
    '120',
    '--max-filesize',
    tostring(200 * 1024 * 1024),
    '--output',
    file,
    url,
  })
end

--- Fetches, checks and unpacks into the empty folder `scratch`, and then moves what it has into
--- `folder`. Returns what went wrong.
local function fetch(folder, scratch, target)
  local release = M.release
  local name = ('querent-%s.tar.gz'):format(target)
  local url = ('%s/v%s/%s'):format(M.source, release.version, name)
  local package = scratch .. '/' .. name

  local answer = download(url, package)
  if answer.code ~= 0 then
    return ('the download of %s failed: %s\nTry `:Querent install` again, or use `:Querent build`.'):format(
      url,
      vim.trim(answer.stderr) ~= '' and vim.trim(answer.stderr) or 'curl ended with code ' .. answer.code
    )
  end

  local command = summer()
  table.insert(command, package)
  answer = run(command)
  local sum = answer.code == 0 and answer.stdout:match('^%x+')
  if sum ~= release.sums[target] then
    return (
      'the downloaded file is not the one of release %s: its SHA-256 sum is another one. It is '
      .. 'deleted and nothing of it was run. A download can arrive damaged, so try again. If it '
      .. 'happens again, don\'t use that file, and report it.'
    ):format(release.version)
  end

  answer = run(vim.list_extend({ 'tar', '-xzmf', package, '-C', scratch }, FILES))
  if answer.code ~= 0 then
    return 'the package could not be unpacked: ' .. vim.trim(answer.stderr)
  end

  answer = run({ scratch .. '/querent', '--version' })
  if answer.code ~= 0 or vim.trim(answer.stdout) ~= 'querent ' .. release.version then
    return ('the downloaded program does not run here: %s\n`:Querent build` builds one for this computer.'):format(
      vim.trim(answer.stderr .. answer.stdout)
    )
  end

  for _, file in ipairs(FILES) do
    local moved, problem = vim.uv.fs_rename(scratch .. '/' .. file, folder .. '/' .. file)
    if not moved then
      return ('cannot put the program into %s: %s'):format(folder, problem)
    end
  end
end

--- What is left of an installation that Neovim was closed in the middle of.
local function sweep(folder)
  for name, kind in vim.fs.dir(folder) do
    local path = folder .. '/' .. name
    local its = kind == 'directory' and name:find('^%.install%-') and vim.uv.fs_stat(path)
    if its and os.time() - its.mtime.sec > 24 * 60 * 60 then
      vim.fn.delete(path, 'rf')
    end
  end
end

--- What still is in the way of the new program.
local function and_then()
  local lines = {}
  local found = program.find()
  if found and vim.uv.fs_realpath(found) ~= vim.uv.fs_realpath(program.installed) then
    local why = require('querent.config').options.program and 'the option `program` names it'
      or 'it is on your PATH'
    table.insert(lines, ('Querent still uses %s, because %s.'):format(found, why))
  end
  local status = run({ program.installed, 'status' })
  local version = status.stdout:match('version%s+(%S+)')
  if (status.code == 0 and version ~= M.release.version) or (status.code ~= 0 and not status.stderr:find('no engine is running')) then
    table.insert(
      lines,
      ('An engine from before may still run. `:!%s stop` ends it, and with it its sessions, '):format(
        vim.fn.shellescape(program.installed, true)
      ) .. 'so open transactions are rolled back. The next command starts the new one.'
    )
  end
  return table.concat(lines, '\n')
end

local function install()
  local unavailable = M.unavailable()
  if unavailable then
    util.warn(unavailable .. '.\n`:Querent build` builds the program, which needs Rust from https://rustup.rs.')
    return
  end
  for _, needed in ipairs({ 'curl', 'tar' }) do
    if vim.fn.executable(needed) == 0 then
      util.warn(
        ('`:Querent install` needs the program `%s`, which is not on your PATH. Install it, or use `:Querent build`.'):format(
          needed
        )
      )
      return
    end
  end
  if not summer() then
    util.warn('`:Querent install` needs `sha256sum` or `shasum` to check the download. Without one it installs nothing.')
    return
  end

  local folder = vim.fs.dirname(program.installed)
  local made = pcall(vim.fn.mkdir, folder, 'p')
  local scratch = made and vim.uv.fs_mkdtemp(folder .. '/.install-XXXXXX')
  if not scratch then
    util.warn(('cannot write into %s, the folder of the plugin'):format(program.root))
    return
  end
  sweep(folder)

  util.say(('downloading querent %s ...'):format(M.release.version))
  local problem = fetch(folder, scratch, (system()))
  vim.fn.delete(scratch, 'rf')
  if problem then
    util.warn(problem)
    return
  end
  local more = and_then()
  -- The list of connections may still say that the program is missing.
  if package.loaded['querent.sidebar'] then
    require('querent.sidebar').refresh()
  end
  util.say(
    ('installed querent %s as %s'):format(M.release.version, program.installed)
      .. (more ~= '' and '\n' .. more or '')
  )
end

function M.run()
  if running then
    util.say('the installation is still running')
    return
  end
  running = true
  async.go(function()
    local finished, problem = xpcall(install, debug.traceback)
    running = false
    if not finished then
      util.warn('the installation failed: ' .. problem)
    end
  end)
end

return M
