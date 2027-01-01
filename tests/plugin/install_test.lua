--- Getting the program: `:Querent install` with a server on this computer in the place of GitHub
--- and a stand-in for the program, `:Querent build` with a stand-in for `cargo`, which program then
--- runs, and `:Querent stop`. Each test has a copy of the plugin, so that nothing is installed into
--- the repository.
local world = require('world')

local function sh(command, options)
  local answer = vim.system(command, vim.tbl_extend('keep', options or {}, { text = true })):wait()
  assert(answer.code == 0, ('%s: %s'):format(table.concat(command, ' '), answer.stderr))
  return answer.stdout
end

local function write(path, text, mode)
  vim.fn.mkdir(vim.fs.dirname(path), 'p')
  local file = assert(io.open(path, 'wb'))
  file:write(text)
  file:close()
  if mode then
    vim.uv.fs_chmod(path, tonumber(mode, 8))
  end
end

local function exists(path)
  return vim.uv.fs_stat(path) ~= nil
end

local function contents(path)
  return exists(path) and table.concat(vim.fn.readfile(path), '\n') or ''
end

local TARGET = (function()
  local its = vim.uv.os_uname()
  local machine = its.machine == 'arm64' and 'aarch64' or its.machine
  return machine .. (its.sysname == 'Darwin' and '-apple-darwin' or '-unknown-linux-musl')
end)()

local server

local function certificate(folder, name)
  sh({
    'openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=localhost',
    '-addext', 'subjectAltName=DNS:localhost', '-keyout', folder .. '/' .. name .. '.key', '-out',
    folder .. '/' .. name .. '.pem',
  })
end

--- A folder with a certificate, the releases and a server, made once.
local function serving()
  if server then
    return server
  end
  local folder = world.folder .. '/install'
  vim.fn.mkdir(folder .. '/releases', 'p')
  certificate(folder, 'ours')
  certificate(folder, 'other')
  local ports
  local process = vim.system({
    'python3', '-I', world.root .. '/tests/plugin/install_server.py',
    folder .. '/releases', folder .. '/ours.pem', folder .. '/ours.key',
  }, {
    text = true,
    stdout = function(_, data)
      ports = ports or (data and { data:match('(%d+) (%d+)') })
    end,
  })
  assert(vim.wait(30000, function()
    return ports ~= nil
  end, 20), 'the server did not start')
  server = {
    folder = folder,
    source = 'https://localhost:' .. ports[1],
    plain = 'http://localhost:' .. ports[2],
    ssh_key = folder .. '/no-key',
  }
  -- The tests of this file run in one process, and the server ends with it.
  vim.api.nvim_create_autocmd('VimLeavePre', {
    callback = function()
      process:kill('sigterm')
    end,
  })
  return server
end

--- Where the stand-in writes down that it has run, and with what.
local function trace()
  return serving().folder .. '/trace'
end

local function ran()
  return contents(trace())
end

--- A program that says a version. `status` is what it does for `querent status`.
local function stand_in(version, status, silent)
  return ([[#!/bin/sh
echo "ran $*" >> '%s'
[ -e "$(dirname "$0")/extra" ] && echo "next to extra" >> '%s'
[ "$1" = --version ] && ]] .. (silent and 'exec sleep 600\n' or '') .. [[[ "$1" = --version ] && echo "querent %s" && exit 0
[ "$1" = status ] && { %s; }
echo "querent: no engine is running" >&2
exit 1
]]):format(trace(), trace(), version, status or 'false')
end

--- A release, and what the plugin knows about it. Options: `says` is the version that the program
--- reports, `status` as above, and `big` makes the package too large to arrive in one piece.
local function release(version, options)
  options = options or {}
  local folder = serving().folder .. '/releases/v' .. version
  local stage = folder .. '.stage'
  write(stage .. '/querent', stand_in(options.says or version, options.status, options.silent), '755')
  local files = { 'querent', 'LICENSE', 'THIRD-PARTY-LICENSES.txt', 'RUST-LIBRARY-LICENSES.html' }
  for index = 2, #files do
    write(stage .. '/' .. files[index], files[index])
  end
  if options.big then
    write(stage .. '/LICENSE', vim.uv.random(512 * 1024))
  end
  -- Something that no package holds.
  write(stage .. '/extra', 'extra')
  table.insert(files, 'extra')
  vim.fn.mkdir(folder, 'p')
  local package = ('%s/querent-%s.tar.gz'):format(folder, TARGET)
  sh(vim.list_extend({ 'tar', '-czf', package, '-C', stage }, files))
  local sum = sh(vim.fn.executable('sha256sum') == 1 and { 'sha256sum', package } or { 'shasum', '-a', '256', package })
  local requests = tonumber(
    table.concat(vim.fn.readfile(world.root .. '/lua/querent/client.lua'), '\n'):match('\nM%.REQUESTS = (%d+)')
  )
  return { version = version, requests = requests, sums = { [TARGET] = sum:match('^%x+') } }, package
end

local number = 0

--- A folder with links to these programs of this computer, to be the whole `PATH`.
local function only(programs)
  number = number + 1
  local folder = ('%s/path%d'):format(serving().folder, number)
  vim.fn.mkdir(folder, 'p')
  for _, name in ipairs(programs) do
    local found = vim.fn.exepath(name)
    if found ~= '' then
      assert(vim.uv.fs_symlink(found, folder .. '/' .. name))
    end
  end
  return folder
end

--- A plugin that nobody has installed anything into, and how to run a step in it.
local function plugin()
  number = number + 1
  local folder = ('%s/plugin%d'):format(serving().folder, number)
  local home = folder .. '.home'
  vim.fn.mkdir(folder, 'p')
  vim.fn.mkdir(home, 'p')
  sh({ 'cp', '-R', world.root .. '/lua', world.root .. '/plugin', folder })
  -- Without an index, as a clone that `vim.pack` has not made.
  write(folder .. '/doc/querent.txt', contents(world.root .. '/doc/querent.txt') .. '\n')
  local its = { folder = folder, home = home, program = folder .. '/bin/querent' }

  function its.knows(of)
    write(folder .. '/lua/querent/release.lua', 'return ' .. vim.inspect(of))
  end

  --- Besides what the driver reads: `release`, `path` for `PATH`, `env`.
  function its.run(wanted)
    wanted = vim.tbl_extend('keep', wanted or {}, { plugin = folder, source = serving().source })
    if wanted.release then
      its.knows(wanted.release)
    end
    write(folder .. '.json', vim.json.encode(wanted))
    write(trace(), '')
    local answer = vim.system({
      vim.v.progpath, '--clean', '--headless', '-l', world.root .. '/tests/plugin/install_driver.lua', folder .. '.json',
    }, {
      text = true,
      timeout = 90000,
      env = vim.tbl_extend('force', {
        CURL_CA_BUNDLE = serving().folder .. '/ours.pem',
        HOME = home,
        CURL_HOME = home,
        XDG_CONFIG_HOME = home,
        XDG_STATE_HOME = home,
        XDG_DATA_HOME = home,
        XDG_CACHE_HOME = home,
        -- Without the program that the developer may have on their PATH.
        PATH = wanted.path or '/usr/bin:/bin',
        -- Never the user's own key, folders or engine.
        QUERENT_SSH_KEY = serving().ssh_key,
        QUERENT_STATE_DIR = home .. '/s',
        QUERENT_CONFIG_DIR = home .. '/c',
        NO_PROXY = '*',
      }, wanted.env or {}),
    }):wait()
    return answer.stdout .. answer.stderr
  end

  function its.version()
    return exists(its.program) and vim.trim(sh({ its.program, '--version' })) or nil
  end

  --- What downloads have left behind.
  function its.left()
    return vim.tbl_map(vim.fs.basename, vim.fn.glob(folder .. '/bin/.{install,build}-*', true, true))
  end

  return its
end

local function says(output, part)
  assert(output:find(part, 1, true), ('no %q in:\n%s'):format(part, output))
end

local function says_not(output, part)
  assert(not output:find(part, 1, true), ('%q in:\n%s'):format(part, output))
end

--- Installs 0.1.0, then tries to install something that must be refused. The old program stays.
--- Also returns what has run during the refused attempt.
local function refused(its, part, wanted)
  if not its.version() then
    says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
  end
  local output = its.run(wanted)
  local it_ran = ran()
  says(output, part)
  says_not(output, 'installed querent')
  assert(its.version() == 'querent 0.1.0', 'the program from before is gone or another one')
  assert(#its.left() == 0, vim.inspect(its.left()))
  return output, it_ran
end

return {
  {
    'install fetches the program of the release, and a newer one takes its place',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0'), action = 'find' }), '`:Querent install` downloads it')
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      assert(its.version() == 'querent 0.1.0')
      assert(exists(its.folder .. '/bin/THIRD-PARTY-LICENSES.txt'))
      says(contents(its.folder .. '/doc/tags'), 'querent-install')
      says_not(ran(), 'extra')
      assert(not exists(its.folder .. '/bin/extra'))
      local newer = release('0.2.0')
      newer.requests = newer.requests + 1
      says(its.run({ release = newer }), 'installed querent 0.2.0')
      assert(its.version() == 'querent 0.2.0')
      assert(#its.left() == 0, vim.inspect(its.left()))
    end,
  },
  {
    'install reads the release from the disk, not what was loaded before an update',
    function()
      local its = plugin()
      local old, new = release('0.1.0'), release('0.2.0')
      says(its.run({ release = old, then_release = 'return ' .. vim.inspect(new) }), 'installed querent 0.2.0')
    end,
  },
  {
    'install never runs a program whose sum is another one, and keeps the old one',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      local bad = release('0.1.1')
      bad.sums[TARGET] = ('0'):rep(64)
      local _, it_ran = refused(its, 'SHA-256 sum is another one', { release = bad })
      assert(it_ran == '', 'it has run: ' .. it_ran)
    end,
  },
  {
    'install refuses a program that says another version, and keeps the old one',
    function()
      local its = plugin()
      refused(its, 'does not run here', { release = release('0.1.2', { says = '9.9.9' }) })
    end,
  },
  {
    'install keeps the old program when a download is cut off or is not there',
    function()
      local its = plugin()
      local next_release, package = release('0.1.3')
      write(package .. '.cut', '')
      refused(its, 'the download of', { release = next_release })
      refused(its, '404', { release = next_release, source = serving().source .. '/nowhere' })
      refused(its, 'the download of', { release = next_release, source = 'https://localhost:1' })
    end,
  },
  {
    'install uses https only, also after a redirect, and checks the certificate',
    function()
      local its = plugin()
      local next_release = release('0.1.4')
      -- Each of these would get the right file, if it were let.
      refused(its, 'the download of', { release = next_release, source = serving().plain })
      refused(its, 'the download of', { release = next_release, source = serving().source .. '/to-http' })
      refused(its, 'the download of', {
        release = next_release,
        env = { CURL_CA_BUNDLE = serving().folder .. '/other.pem' },
      })
    end,
  },
  {
    'install does not read the .curlrc of the user',
    function()
      local its = plugin()
      write(its.home .. '/.curlrc', ('dump-header = "%s/was-read"\n'):format(its.home))
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      assert(not exists(its.home .. '/was-read'), 'curl has read it')
    end,
  },
  {
    'install says what is missing and installs nothing that it cannot check',
    function()
      local its = plugin()
      local next_release = release('0.1.5')
      says(its.run({ release = next_release, path = only({}) }), 'needs the program `curl`')
      local without_sums = only({ 'curl', 'tar', 'gzip', 'sh' })
      says(its.run({ release = next_release, path = without_sums }), 'needs `sha256sum` or `shasum`')
      assert(its.version() == nil)
    end,
  },
  {
    'install says why there is nothing to download, and what else one can do',
    function()
      local its = plugin()
      local next_release = release('0.1.6')
      local elsewhere = { sysname = 'FreeBSD', machine = 'amd64' }
      says(its.run({ release = next_release, uname = elsewhere }), 'no finished program for FreeBSD on amd64')
      says(its.run({ release = next_release, uname = elsewhere, action = 'find' }), '`:Querent build` builds it')
      says(its.run({ release = { sums = {}, requests = 0 } }), 'there is no release with finished programs yet')
      next_release.requests = next_release.requests - 1
      for _, action in ipairs({ 'install', 'find' }) do
        local output = its.run({ release = next_release, action = action })
        says(output, 'newer than the last release, 0.1.6')
        says(output, '`:Querent build`')
        says(output, "vim.version.range('*')")
      end
      assert(its.version() == nil)
    end,
  },
  {
    'the program of the plugin comes before the one on the PATH and the one of cargo',
    function()
      local its = plugin()
      local path = only({})
      local built = its.folder .. '/target/release/querent'
      write(path .. '/querent', stand_in('1.0.0'), '755')
      write(built, stand_in('2.0.0'), '755')
      write(its.program, stand_in('3.0.0'), '755')
      -- The times mean nothing: the one of cargo is the newest.
      assert(vim.uv.fs_utime(its.program, 1000, 1000))
      local function found()
        return its.run({ action = 'find', path = path })
      end
      says(found(), its.program)
      vim.uv.fs_unlink(its.program)
      says(found(), path .. '/querent')
      vim.uv.fs_unlink(path .. '/querent')
      says(found(), built)
      write(path .. '/named', stand_in('4.0.0'), '755')
      write(its.program, stand_in('3.0.0'), '755')
      says(its.run({ action = 'find', path = path, program = path .. '/named' }), path .. '/named')
    end,
  },
  {
    'build puts the program where install does, also when cargo had nothing to do',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      local built = its.folder .. '/target/release/querent'
      write(built, stand_in('0.7.0'), '755')
      -- Older than what was installed, as cargo leaves it when the source is the same.
      assert(vim.uv.fs_utime(built, 1000, 1000))
      local path = only({ 'sh' })
      write(path .. '/cargo', '#!/bin/sh\nexit 0\n', '755')
      vim.uv.fs_unlink(its.folder .. '/doc/tags')
      says(its.run({ action = 'build', path = path .. ':/usr/bin:/bin' }), 'built querent 0.7.0')
      says(contents(its.folder .. '/doc/tags'), 'querent-install')
      assert(its.version() == 'querent 0.7.0')
      assert(not exists(its.folder .. '/bin/THIRD-PARTY-LICENSES.txt'))
      assert(#its.left() == 0, vim.inspect(its.left()))
    end,
  },
  {
    'install says how to end an engine from before, and names a program that the option puts first',
    function()
      local its = plugin()
      local output = its.run({ release = release('0.3.0', { status = 'echo "version   0.2.0"; exit 0' }) })
      says(output, 'installed querent 0.3.0')
      says(output, '`:Querent stop` ends it')
      says(output, 'transactions are rolled back')
      local named = serving().folder .. '/named'
      write(named, '#!/bin/sh\n', '755')
      output = its.run({ release = release('0.3.1'), program = named })
      says(output, 'because the option `program` names it')
      says_not(output, 'ends it')
    end,
  },
  {
    'a build says how to end the engine from before, which has the same version',
    function()
      local its = plugin()
      local same = release('0.3.0', { status = 'echo "version   0.3.0"; exit 0' })
      says_not(its.run({ release = same }), ':Querent stop')
      write(its.folder .. '/target/release/querent', stand_in('0.3.0', 'echo "version   0.3.0"; exit 0'), '755')
      local path = only({ 'sh' })
      write(path .. '/cargo', '#!/bin/sh\nexit 0\n', '755')
      local output = its.run({ action = 'build', path = path .. ':/usr/bin:/bin' })
      says(output, 'built querent 0.3.0')
      says(output, 'The engine from before still runs. `:Querent stop` ends it')
    end,
  },
  {
    'install does not wait for ever for an engine that says nothing',
    function()
      local its = plugin()
      local output = its.run({ release = release('0.4.0', { status = 'exec sleep 600' }) })
      says(output, 'installed querent 0.4.0')
      says(output, 'did not answer within 10 seconds')
    end,
  },
  {
    'install can be cancelled, and clears what an ended Neovim has left',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      local next_release, package = release('0.5.0', { big = true })
      write(package .. '.stall', '')
      local ended = vim.system({ 'true' })
      ended:wait()
      vim.fn.mkdir(('%s/bin/.install-%d-dead'):format(its.folder, ended.pid), 'p')
      local own = ('.install-%d-alive'):format(vim.uv.os_getpid())
      vim.fn.mkdir(its.folder .. '/bin/' .. own, 'p')
      says(its.run({ release = next_release, action = 'cancel' }), 'the installation was cancelled')
      assert(its.version() == 'querent 0.1.0')
      assert(vim.deep_equal(its.left(), { own }), vim.inspect(its.left()))
    end,
  },
  {
    'install does not wait for ever for a program that says nothing',
    function()
      local its = plugin()
      refused(its, 'did not say its version within 10 seconds', { release = release('0.6.0', { silent = true }) })
    end,
  },
  {
    'install asks what the plugin on the disk needs, not the one that was loaded',
    function()
      local its = plugin()
      local next_release = release('0.1.0')
      says(
        its.run({ release = next_release, then_requests = next_release.requests + 1 }),
        'newer than the last release'
      )
      assert(its.version() == nil)
    end,
  },
  {
    'the program is moved last, so a failure before it leaves the old one',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      local licenses = its.folder .. '/bin/THIRD-PARTY-LICENSES.txt'
      vim.uv.fs_unlink(licenses)
      write(licenses .. '/in-the-way', '')
      refused(its, 'cannot put the program', { release = release('0.7.0') })
    end,
  },
  {
    'a build that fails changes nothing, and one that works replaces the program in one step',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      -- What an earlier build has left.
      write(its.folder .. '/target/release/querent', stand_in('0.8.0'), '755')
      local path = only({ 'sh' })
      write(path .. '/cargo', '#!/bin/sh\nexit 1\n', '755')
      local output = its.run({ action = 'failing build', path = path .. ':/usr/bin:/bin' })
      says_not(output, 'built querent')
      assert(its.version() == 'querent 0.1.0')
      -- Another name for the old file: it keeps its content only when the file isn't written over.
      local before = its.folder .. '/before'
      assert(vim.uv.fs_link(its.program, before))
      write(path .. '/cargo', '#!/bin/sh\nexit 0\n', '755')
      says(its.run({ action = 'build', path = path .. ':/usr/bin:/bin' }), 'built querent 0.8.0')
      says(contents(before), 'querent 0.1.0')
    end,
  },
  {
    'one installation at a time, and Neovim leaves nothing behind when it is quit',
    function()
      local its = plugin()
      local output = its.run({ release = release('0.1.0'), action = 'twice' })
      says(output, 'the installation is still running')
      assert(select(2, output:gsub('installed querent', '')) == 1, output)
      local next_release, package = release('0.9.0', { big = true })
      write(package .. '.stall', '')
      says(its.run({ release = next_release, action = 'quit' }), 'quitting')
      assert(#its.left() == 0, vim.inspect(its.left()))
      assert(vim.wait(30000, function()
        return not sh({ 'ps', 'ax', '-o', 'command=' }):find(its.folder .. '/bin/.install-', 1, true)
      end, 100), 'curl still runs')
    end,
  },
  {
    'after an update the plugin says what gets the new program',
    function()
      local its = plugin()
      local output = its.run({ release = release('0.1.0'), action = 'updated' })
      says(output, 'Querent: the plugin was updated. Start Neovim again, then `:Querent install`')
      -- Once: nothing is said about an update of another plugin.
      assert(select(2, output:gsub('was updated', '')) == 1, output)
      output = its.run({ release = { sums = {}, requests = 0 }, action = 'updated' })
      says(output, 'Start Neovim again, then `:Querent build`')
    end,
  },
  {
    'health compares the program with the release of the plugin, not with its sources',
    function()
      local its = plugin()
      says(its.run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      local output = its.run({ release = release('0.2.0'), action = 'health' })
      says(output, 'and the release of the plugin is 0.2.0')
      write(its.program, stand_in('9.0.0'), '755')
      output = its.run({ release = release('0.2.0'), action = 'health' })
      says(output, 'version 9.0.0')
      says_not(output, 'and the release of the plugin')
    end,
  },
  {
    'querent stop says what ends with the engine and asks, and then the demo can be had',
    function()
      local key = world.folder .. '/key'
      local env = {
        QUERENT_STATE_DIR = world.folder .. '/s2',
        QUERENT_CONFIG_DIR = world.folder .. '/c2',
        QUERENT_SSH_KEY = key,
        QUERENT_DEMO = '',
      }
      world.stop_later(env)
      -- An engine from before, without the demo.
      sh({ world.program, 'connection', 'list' }, { env = env })
      local editor = world.editor({ env = vim.tbl_extend('force', env, { QUERENT_DEMO = '1' }), width = 100 })
      editor:command('Querent')
      editor:sees('was started without it')
      editor:command('Querent stop')
      editor:sees('Stop the engine')
      editor:sees('Open transactions are rolled back')
      editor:sees('session')
      editor:answers('n')
      editor:sees('the engine keeps running')
      editor:command('Querent stop')
      editor:sees('Stop the engine')
      editor:answers('y')
      editor:sees('the engine has stopped')
      editor:command('Querent refresh')
      editor:sees('demo demo')

      -- The line of `status` is checked in `crates/cli/tests/approve.rs`.
      local named = world.folder .. '/with-window'
      write(
        named,
        ('#!/bin/sh\n%s "$@"\n[ "$1" != status ] || echo "window    the one is open"\n'):format(world.program),
        '755'
      )
      editor = world.editor({ env = env, width = 100, setup = { program = named } })
      editor:command('Querent stop')
      editor:sees('ends only when you have closed it')
      editor:answers('n')
      editor:sees('the engine keeps running')
    end,
  },
}
