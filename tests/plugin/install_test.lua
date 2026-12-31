--- `:Querent install`, with a server on this computer in the place of GitHub and a stand-in for the
--- program. Each test has a copy of the plugin, so that nothing is installed into the repository.
local world = require('world')

local function sh(command, options)
  local answer = vim.system(command, vim.tbl_extend('keep', options or {}, { text = true })):wait()
  assert(answer.code == 0, ('%s: %s'):format(table.concat(command, ' '), answer.stderr))
  return answer.stdout
end

local function write(path, text)
  local file = assert(io.open(path, 'wb'))
  file:write(text)
  file:close()
end

local function exists(path)
  return vim.uv.fs_stat(path) ~= nil
end

local TARGET = (function()
  local its = vim.uv.os_uname()
  local machine = its.machine == 'arm64' and 'aarch64' or its.machine
  return machine .. (its.sysname == 'Darwin' and '-apple-darwin' or '-unknown-linux-musl')
end)()

local server

--- A folder with a certificate, the releases and a server, made once.
local function serving()
  if server then
    return server
  end
  local folder = world.folder .. '/install'
  vim.fn.mkdir(folder .. '/releases', 'p')
  sh({
    'openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2', '-subj', '/CN=localhost',
    '-addext', 'subjectAltName=DNS:localhost', '-keyout', folder .. '/key.pem', '-out', folder .. '/ca.pem',
  })
  local port
  local process = vim.system({
    'python3', '-I', world.root .. '/tests/plugin/install_server.py',
    folder .. '/releases', folder .. '/ca.pem', folder .. '/key.pem',
  }, {
    text = true,
    stdout = function(_, data)
      port = port or (data and data:match('%d+'))
    end,
  })
  assert(vim.wait(30000, function()
    return port ~= nil
  end, 20), 'the server did not start')
  server = { folder = folder, source = 'https://localhost:' .. port, process = process }
  -- The tests of this file run in one process, and the server ends with it.
  vim.api.nvim_create_autocmd('VimLeavePre', {
    callback = function()
      process:kill('sigterm')
    end,
  })
  return server
end

--- A release whose program only says its version, and what the plugin knows about it.
--- `engine` is the version of an engine that it finds running.
local function release(version, engine)
  local folder = serving().folder .. '/releases/v' .. version
  local stage = folder .. '.stage'
  vim.fn.mkdir(folder, 'p')
  vim.fn.mkdir(stage, 'p')
  local status = engine and ('echo "version   %s"; exit 0'):format(engine)
    or 'echo "querent: no engine is running" >&2; exit 1'
  write(stage .. '/querent', ([[#!/bin/sh
[ "$1" = --version ] && echo "querent %s" && exit 0
%s
]]):format(version, status))
  vim.uv.fs_chmod(stage .. '/querent', tonumber('755', 8))
  for _, name in ipairs({ 'LICENSE', 'THIRD-PARTY-LICENSES.txt', 'RUST-LIBRARY-LICENSES.html' }) do
    write(stage .. '/' .. name, name)
  end
  local package = ('%s/querent-%s.tar.gz'):format(folder, TARGET)
  sh({ 'tar', '-czf', package, '-C', stage, 'querent', 'LICENSE', 'THIRD-PARTY-LICENSES.txt', 'RUST-LIBRARY-LICENSES.html' })
  local sum = sh(vim.fn.executable('sha256sum') == 1 and { 'sha256sum', package } or { 'shasum', '-a', '256', package })
  local requests = tonumber(
    table.concat(vim.fn.readfile(world.root .. '/lua/querent/client.lua'), '\n'):match('M%.REQUESTS = (%d+)')
  )
  return { version = version, requests = requests, sums = { [TARGET] = sum:match('^%x+') } }, package
end

local number = 0

--- A plugin that nobody has installed anything into, and how to run the command in it.
local function plugin()
  number = number + 1
  local folder = ('%s/plugin%d'):format(serving().folder, number)
  vim.fn.mkdir(folder, 'p')
  sh({ 'cp', '-R', world.root .. '/lua', world.root .. '/plugin', folder })

  local function run(wanted, path)
    wanted = vim.tbl_extend('keep', wanted, { plugin = folder, source = serving().source })
    write(folder .. '.json', vim.json.encode(wanted))
    local answer = vim.system({
      vim.v.progpath, '--clean', '--headless', '-l', world.root .. '/tests/plugin/install_driver.lua', folder .. '.json',
    }, {
      text = true,
      timeout = 90000,
      env = {
        CURL_CA_BUNDLE = serving().folder .. '/ca.pem',
        -- Without the program that the developer may have on their PATH.
        PATH = path or '/usr/bin:/bin',
        QUERENT_STATE_DIR = folder .. '/state',
        NO_PROXY = '*',
      },
    }):wait()
    -- Nothing of the download stays, however it has ended.
    local left = vim.fn.glob(folder .. '/bin/.install-*', true, true)
    assert(#left == 0, vim.inspect(left))
    return answer.stdout .. answer.stderr
  end

  return run, folder .. '/bin/querent'
end

local function says(output, part)
  assert(output:find(part, 1, true), ('no %q in:\n%s'):format(part, output))
end

return {
  {
    'install fetches the program of the release, and a newer one takes its place',
    function()
      local run, program = plugin()
      says(run({ release = release('0.1.0'), missing = true }), '`:Querent install` downloads it')
      says(run({ release = release('0.1.0') }), 'installed querent 0.1.0')
      says(sh({ program, '--version' }), 'querent 0.1.0')
      assert(exists(vim.fs.dirname(program) .. '/THIRD-PARTY-LICENSES.txt'))
      local newer = release('0.2.0')
      newer.requests = newer.requests + 1
      says(run({ release = newer }), 'installed querent 0.2.0')
      says(sh({ program, '--version' }), 'querent 0.2.0')
    end,
  },
  {
    'install says how to end an engine from before, and names a program that comes first',
    function()
      local run = plugin()
      local output = run({ release = release('0.3.0', '0.2.0') })
      says(output, 'installed querent 0.3.0')
      says(output, 'stop` ends it')
      says(output, 'open transactions are rolled back')
      local other = serving().folder .. '/on-path'
      vim.fn.mkdir(other, 'p')
      write(other .. '/querent', '#!/bin/sh\n')
      vim.uv.fs_chmod(other .. '/querent', tonumber('755', 8))
      output = run({ release = release('0.3.1') }, other .. ':/usr/bin:/bin')
      says(output, 'because it is on your PATH')
      assert(not output:find('ends it', 1, true), output)
    end,
  },
  {
    'install deletes a program with another sum and never runs it',
    function()
      local run, program = plugin()
      local its = release('0.1.1')
      its.sums[TARGET] = ('0'):rep(64)
      says(run({ release = its }), 'SHA-256 sum is another one')
      assert(not exists(program))
    end,
  },
  {
    'install says when a download is cut off, is not there, or there is no connection',
    function()
      local run, program = plugin()
      local its, package = release('0.1.2')
      write(package .. '.cut', '')
      says(run({ release = its }), 'the download of')
      says(run({ release = its, source = serving().source .. '/nowhere' }), '404')
      says(run({ release = its, source = 'https://localhost:1' }), 'the download of')
      says(run({ release = its, source = 'http://localhost:1' }), 'the download of')
      assert(not exists(program))
    end,
  },
  {
    'install says what is missing without curl, on another system and without a fitting release',
    function()
      local run, program = plugin()
      local its = release('0.1.3')
      local empty = serving().folder .. '/no-curl'
      vim.fn.mkdir(empty, 'p')
      says(run({ release = its }, empty), 'needs the program `curl`')
      local elsewhere = { sysname = 'FreeBSD', machine = 'amd64' }
      says(run({ release = its, uname = elsewhere }), 'no finished program for FreeBSD on amd64')
      says(run({ release = its, uname = elsewhere, missing = true }), '`:Querent build` builds it')
      says(run({ release = { sums = {}, requests = 0 } }), 'there is no release with finished programs yet')
      its.requests = its.requests - 1
      says(run({ release = its }), 'newer than the last release, 0.1.3')
      assert(not exists(program))
    end,
  },
}
