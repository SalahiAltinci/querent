--- `:Querent install` and `:Querent build`: get the program that belongs to this version of the
--- plugin, and keep it as `bin/querent` in the folder of the plugin. See "Packages" in
--- docs/design.md.
local async = require('querent.async')
local program = require('querent.program')
local util = require('querent.util')

local M = {}

--- Where the releases are. Another place only for tests.
M.source = 'https://github.com/SalahiAltinci/querent/releases/download'

local TARGETS = {
  Darwin = { arm64 = 'aarch64-apple-darwin', x86_64 = 'x86_64-apple-darwin' },
  Linux = { aarch64 = 'aarch64-unknown-linux-musl', x86_64 = 'x86_64-unknown-linux-musl' },
}

--- What a package holds. The program comes last, because it is what counts as installed.
local FILES = { 'LICENSE', 'THIRD-PARTY-LICENSES.txt', 'RUST-LIBRARY-LICENSES.html', 'querent' }

--- How long the program may take to say its version or what its engine does, in milliseconds.
local ANSWER = 10000

--- How `vim.pack.add` follows releases only.
M.FOLLOW = "`version = vim.version.range('*')` in `vim.pack.add`"

local running = false
--- The download that runs, its folder, and whether the user has had enough of it.
local job, scratch, cancelled

local function system()
  local its = vim.uv.os_uname()
  return (TARGETS[its.sysname] or {})[its.machine], ('%s on %s'):format(its.sysname, its.machine)
end

local function read(path)
  local file = io.open(path, 'r')
  local text = file and file:read('*a')
  if file then
    file:close()
  end
  return text or ''
end

--- The release of the plugin as it is on the disk now. After an update, what this Neovim has
--- loaded is from before it.
function M.release()
  local ok, release = pcall(dofile, program.root .. '/lua/querent/release.lua')
  return ok and type(release) == 'table' and release or { requests = 0, sums = {} }
end

--- `REQUESTS` of the plugin on the disk.
local function needed_requests()
  local text = read(program.root .. '/lua/querent/client.lua')
  return tonumber(text:match('\nM%.REQUESTS = (%d+)')) or require('querent.client').REQUESTS
end

--- Why there is nothing to download for this plugin on this computer, or nothing if there is.
--- The second result says that the plugin is newer than the last release.
function M.unavailable()
  local release = M.release()
  if not release.version then
    return 'there is no release with finished programs yet'
  end
  if release.requests < needed_requests() then
    return ('this version of the plugin is newer than the last release, %s, whose program is too old for it'):format(
      release.version
    ), true
  end
  local target, name = system()
  if not target or not release.sums[target] then
    return ('there is no finished program for %s'):format(name)
  end
end

--- What one can do when there is nothing to download.
function M.instead(newer)
  local build = '`:Querent build` builds the program, which needs Rust from https://rustup.rs.'
  if newer then
    return build .. '\nOr follow the releases only, with ' .. M.FOLLOW .. ', see `:help querent-install`.'
  end
  return build
end

--- The command that prints the SHA-256 sum of a file.
local function summer()
  if vim.fn.executable('sha256sum') == 1 then
    return { 'sha256sum' }
  elseif vim.fn.executable('shasum') == 1 then
    return { 'shasum', '-a', '256' }
  end
end

--- Runs a program and waits for it. Never fails: what can't be started has the code -1. One that
--- takes longer than `timeout` is ended and has `timed_out`.
--- @return { code: integer, stdout: string, stderr: string, timed_out: boolean? }
function M.command(command, timeout, started)
  return async.wait(function(done)
    local ok, its = pcall(vim.system, command, { text = true, timeout = timeout }, vim.schedule_wrap(function(answer)
      answer.timed_out = timeout ~= nil and answer.code == 124
      done(answer)
    end))
    if not ok then
      done({ code = -1, stdout = '', stderr = tostring(its) })
    elseif started then
      started(its)
    end
  end)
end

--- Says from time to time how much has arrived. Returns what ends that.
local function progress(file, version)
  local timer = assert(vim.uv.new_timer(), 'libuv has no memory for a timer')
  timer:start(3000, 3000, vim.schedule_wrap(function()
    local its = job and vim.uv.fs_stat(file)
    if its then
      util.say(
        ('downloading querent %s, %.1f MB so far. `:Querent install cancel` stops it'):format(version, its.size / 1e6)
      )
    end
  end))
  return function()
    timer:stop()
    timer:close()
  end
end

local function download(url, file, version)
  local stop = progress(file, version)
  local answer = M.command({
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
  }, nil, function(its)
    job = its
  end)
  job = nil
  stop()
  return answer
end

--- Why a program that was asked for its version isn't the one that was meant.
local function wrong_version(answer, version)
  if answer.timed_out then
    return ('it did not say its version within %d seconds'):format(ANSWER / 1000)
  elseif answer.code ~= 0 or vim.trim(answer.stdout) ~= 'querent ' .. version then
    return vim.trim(answer.stderr .. answer.stdout)
  end
end

--- Fetches, checks and unpacks into the empty folder `scratch`, and then moves what it has into
--- `folder`. Returns what went wrong.
local function fetch(release, folder, target)
  local name = ('querent-%s.tar.gz'):format(target)
  local url = ('%s/v%s/%s'):format(M.source, release.version, name)
  local package = scratch .. '/' .. name

  local answer = download(url, package, release.version)
  if cancelled then
    return 'the installation was cancelled'
  end
  if answer.code ~= 0 then
    return ('the download of %s failed: %s\nTry `:Querent install` again, or use `:Querent build`.'):format(
      url,
      vim.trim(answer.stderr) ~= '' and vim.trim(answer.stderr) or 'curl ended with code ' .. answer.code
    )
  end

  local command = summer()
  table.insert(command, package)
  answer = M.command(command)
  local sum = answer.code == 0 and answer.stdout:match('^%x+')
  if sum ~= release.sums[target] then
    return (
      'the downloaded file is not the one of release %s: its SHA-256 sum is another one. It is '
      .. 'deleted and nothing of it was run. A download can arrive damaged, so try again. If it '
      .. 'happens again, don\'t use that file, and report it.'
    ):format(release.version)
  end

  answer = M.command(vim.list_extend({ 'tar', '-xzmf', package, '-C', scratch }, FILES))
  if answer.code ~= 0 then
    return 'the package could not be unpacked: ' .. vim.trim(answer.stderr)
  end

  local problem = wrong_version(M.command({ scratch .. '/querent', '--version' }, ANSWER), release.version)
  if problem then
    return ('the downloaded program does not run here: %s\n`:Querent build` builds one for this computer.'):format(
      problem
    )
  end

  for _, file in ipairs(FILES) do
    local moved, why = vim.uv.fs_rename(scratch .. '/' .. file, folder .. '/' .. file)
    if not moved then
      return ('cannot put the program into %s: %s'):format(folder, why)
    end
  end
end

--- What is left of an installation whose Neovim has ended in the middle of it. The name has the
--- number of that Neovim.
local function sweep(folder)
  for name, kind in vim.fs.dir(folder) do
    local process = tonumber(name:match('^%.install%-(%d+)%-'))
    -- Signal 0 only asks whether there is such a process.
    local gone = process and select(3, vim.uv.kill(process, 0)) == 'ESRCH'
    if kind == 'directory' and gone then
      vim.fn.delete(folder .. '/' .. name, 'rf')
    end
  end
end

--- The folder of the program, made if it isn't there, or nothing and why.
local function program_folder()
  local folder = vim.fs.dirname(program.installed)
  local made, why, code = vim.uv.fs_mkdir(folder, tonumber('755', 8))
  -- Another Neovim may make it at the same moment.
  if not made and not (code == 'EEXIST' and vim.fn.isdirectory(folder) == 1) then
    return nil, ('cannot make the folder %s: %s'):format(folder, why)
  end
  return folder
end

--- What still is in the way of the new program.
local function and_then(verb, version)
  local lines = {}
  local found = program.find()
  if found and vim.uv.fs_realpath(found) ~= vim.uv.fs_realpath(program.installed) then
    table.insert(lines, ('Querent still uses %s, because the option `program` names it.'):format(found))
  end
  local status = M.command({ program.installed, 'status' }, ANSWER)
  local its = status.stdout:match('version%s+(%S+)')
  if status.timed_out then
    table.insert(
      lines,
      ('The engine that runs did not answer within %d seconds. `:Querent stop` ends it.'):format(ANSWER / 1000)
    )
  elseif
    -- All builds between two releases have the same version, but what runs now is older than this one.
    (status.code == 0 and (verb == 'built' or its ~= version))
    or (status.code ~= 0 and not status.stderr:find('no engine is running'))
  then
    table.insert(
      lines,
      (status.code == 0 and 'The engine from before still runs.' or 'An engine from before may still run.')
        .. ' `:Querent stop` ends it, and with it its sessions, so open '
        .. 'transactions are rolled back. The next command starts the new one.'
    )
  end
  return table.concat(lines, '\n')
end

--- The index for `:help querent`. `vim.pack` makes it, but not somebody who has added the folder
--- to `runtimepath` by hand.
local function help_index()
  local folder = program.root .. '/doc'
  if not vim.uv.fs_stat(folder .. '/tags') and vim.fn.filewritable(folder) == 2 then
    pcall(vim.cmd.helptags, { folder, magic = { file = false } })
  end
end

--- Says that the new program is in place, and what is left to do.
local function done(verb, version)
  help_index()
  local more = and_then(verb, version)
  -- The list of connections may still say that the program is missing.
  if package.loaded['querent.sidebar'] then
    require('querent.sidebar').refresh()
  end
  util.say(
    ('%s querent %s as %s'):format(verb, version, program.installed) .. (more ~= '' and '\n' .. more or '')
  )
end

local function install()
  local unavailable, newer = M.unavailable()
  if unavailable then
    util.warn(unavailable .. '.\n' .. M.instead(newer))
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

  local release = M.release()
  local folder, why = program_folder()
  if folder then
    scratch, why = vim.uv.fs_mkdtemp(('%s/.install-%d-XXXXXX'):format(folder, vim.uv.os_getpid()))
  end
  if not scratch then
    util.warn(('cannot write into the folder of the plugin: %s'):format(why))
    return
  end
  sweep(folder)

  cancelled = false
  util.say(('downloading querent %s ...'):format(release.version))
  local problem = fetch(release, folder, (system()))
  vim.fn.delete(scratch, 'rf')
  scratch = nil
  if problem then
    util.warn(problem)
    return
  end
  done('installed', release.version)
end

--- Puts what `cargo` has built where the installed program goes: written next to it, then moved.
local function place()
  local folder, why = program_folder()
  if not folder then
    return why
  end
  local next_to = ('%s/.build-%d'):format(folder, vim.uv.os_getpid())
  local copied, problem = vim.uv.fs_copyfile(program.built, next_to)
  if copied then
    copied, problem = vim.uv.fs_rename(next_to, program.installed)
  end
  if not copied then
    vim.uv.fs_unlink(next_to)
    return ('cannot put the program into %s: %s'):format(folder, problem)
  end
  -- These name what is in a downloaded program, not in this one.
  for _, file in ipairs(FILES) do
    if file ~= 'querent' then
      vim.uv.fs_unlink(folder .. '/' .. file)
    end
  end
end

local function build()
  if vim.fn.executable('cargo') == 0 then
    util.warn('`:Querent build` needs Rust, from https://rustup.rs. There is no `cargo` on your PATH.')
    return
  end
  local worked = require('querent.terminal').run(
    program.build,
    { title = 'Build Querent', cwd = program.root, close = true }
  )
  if not worked then
    return
  end
  local problem = place()
  if problem then
    util.warn(problem)
    return
  end
  local answer = M.command({ program.installed, '--version' }, ANSWER)
  done('built', answer.stdout:match('querent (%S+)') or '?')
end

--- One at a time.
local function alone(what, work)
  if running then
    util.say(('%s is still running'):format(running))
    return
  end
  running = what
  async.go(function()
    local finished, problem = xpcall(work, debug.traceback)
    running = false
    if not finished then
      util.warn(what .. ' failed: ' .. problem)
    end
  end)
end

function M.run(what)
  if what == 'cancel' then
    if job then
      cancelled = true
      job:kill('sigterm')
    else
      util.say('nothing is being downloaded')
    end
    return
  elseif what then
    util.warn(('there is no `:Querent install %s`, only `cancel`'):format(what))
    return
  end
  alone('the installation', install)
end

--- What of the two runs now, or `false`.
function M.busy()
  return running
end

function M.build()
  alone('the build', build)
end

--- What to do after `vim.pack` has updated the plugin, whose new files aren't loaded yet.
function M.updated()
  local next_step = M.unavailable() and '`:Querent build`' or '`:Querent install`'
  util.say(('the plugin was updated. Start Neovim again, then %s gets the program for it'):format(next_step))
end

vim.api.nvim_create_autocmd('VimLeavePre', {
  group = vim.api.nvim_create_augroup('querent_install', {}),
  callback = function()
    if job then
      job:kill('sigterm')
    end
    if scratch then
      vim.fn.delete(scratch, 'rf')
    end
  end,
})

return M
