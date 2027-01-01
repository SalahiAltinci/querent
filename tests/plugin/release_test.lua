--- The scripts of a release: scripts/release-publish.py with a repository on this computer in the
--- place of GitHub and a stand-in for `gh`, and what scripts/release-licenses.py takes.
local world = require('world')

local function environment()
  return {
    -- Nothing of the user's: no signing, no hooks, no name.
    GIT_CONFIG_GLOBAL = '/dev/null',
    GIT_CONFIG_NOSYSTEM = '1',
    GIT_AUTHOR_NAME = 'Test',
    GIT_AUTHOR_EMAIL = 'test@example.invalid',
    GIT_COMMITTER_NAME = 'Test',
    GIT_COMMITTER_EMAIL = 'test@example.invalid',
  }
end

local function run(command, options)
  return vim.system(command, vim.tbl_extend('keep', options or {}, { text = true, env = environment() })):wait()
end

local function sh(command, options)
  local answer = run(command, options)
  assert(answer.code == 0, ('%s: %s%s'):format(table.concat(command, ' '), answer.stdout, answer.stderr))
  return vim.trim(answer.stdout)
end

local function write(path, text)
  vim.fn.mkdir(vim.fs.dirname(path), 'p')
  local file = assert(io.open(path, 'wb'))
  file:write(text)
  file:close()
end

local function read(path)
  local file = assert(io.open(path, 'rb'))
  local text = file:read('*a')
  file:close()
  return text
end

local function says(output, part)
  assert(output:find(part, 1, true), ('no %q in:\n%s'):format(part, output))
end

local TARGETS = {
  'aarch64-apple-darwin',
  'x86_64-apple-darwin',
  'aarch64-unknown-linux-musl',
  'x86_64-unknown-linux-musl',
}

--- How a program of each target begins: enough to tell them apart.
local function head(target)
  local arm = target:find('aarch64') ~= nil
  if target:find('apple') then
    return '\207\250\237\254' .. (arm and '\12' or '\7') .. '\0\0\1'
  end
  return '\127ELF' .. ('\0'):rep(14) .. (arm and '\183' or '\62') .. '\0'
end

local function sum(path)
  local command = vim.fn.executable('sha256sum') == 1 and { 'sha256sum', path } or { 'shasum', '-a', '256', path }
  return sh(command):match('^%x+')
end

--- A package with a program that begins as one of `kind` does.
local function package(path, kind, more)
  local stage = path .. '.stage'
  write(stage .. '/querent', head(kind) .. more)
  sh({ 'tar', '-czf', path, '-C', stage, 'querent' })
  vim.fn.delete(stage, 'rf')
end

local number = 0

--- A repository on main, what GitHub has of it, and a draft as the workflow makes it.
--- `requests` is what its client.lua asks for.
local function project(requests)
  number = number + 1
  local folder = ('%s/release%d'):format(world.folder, number)
  local origin, work = folder .. '/origin.git', folder .. '/work'
  local assets = folder .. '/assets'
  vim.fn.mkdir(assets, 'p')
  sh({ 'git', 'init', '--quiet', '--bare', '--initial-branch=main', origin })
  sh({ 'git', 'clone', '--quiet', origin, work })
  for _, path in ipairs({ 'README.md', 'lua/querent/release.lua', 'lua/querent/client.lua', 'scripts/release-publish.py' }) do
    write(work .. '/' .. path, read(world.root .. '/' .. path))
  end
  local client = read(work .. '/lua/querent/client.lua')
  write(work .. '/lua/querent/client.lua', (client:gsub('\nM%.REQUESTS = %d+', '\nM.REQUESTS = ' .. (requests or 7))))
  write(work .. '/Cargo.toml', '[workspace.package]\nversion = "0.1.0"\n')
  sh({ 'git', '-C', work, 'add', '--all' })
  sh({ 'git', '-C', work, 'commit', '--quiet', '--message', 'Everything' })
  sh({ 'git', '-C', work, 'push', '--quiet', 'origin', 'HEAD:main' })
  write(folder .. '/bin/gh', read(world.root .. '/tests/plugin/release_gh.py'))
  vim.uv.fs_chmod(folder .. '/bin/gh', tonumber('755', 8))

  local its = { folder = folder, work = work, origin = origin, assets = assets }
  its.built = sh({ 'git', '-C', work, 'rev-parse', 'HEAD' })

  local lines, sums = {}, {}
  for _, target in ipairs(TARGETS) do
    local name = ('querent-%s.tar.gz'):format(target)
    package(assets .. '/' .. name, target, target .. ' ' .. number)
    sums[target] = sum(assets .. '/' .. name)
    table.insert(lines, sums[target] .. '  ' .. name)
  end
  its.sums, its.lines, its.names = sums, lines, {}
  for _, target in ipairs(TARGETS) do
    its.names[('querent-%s.tar.gz'):format(target)] = sums[target]
  end
  write(assets .. '/SHA256SUMS', table.concat(lines, '\n') .. '\n')

  function its.state(change)
    local path = folder .. '/github.json'
    local state = vim.uv.fs_stat(path) and vim.json.decode(read(path))
      or { releases = { { tag_name = 'v0.1.0', draft = true, target_commitish = its.built } }, built = its.names }
    if change then
      change(state)
    end
    write(path, vim.json.encode(state))
    return state
  end
  its.state()

  --- Runs the script, and answers its question with `answer`. Options: `meanwhile` happens while
  --- the question is on the screen, `version` is given to the script.
  function its.publish(answer, options)
    options = options or {}
    local env = vim.tbl_extend('force', environment(), {
      PATH = folder .. '/bin:' .. vim.env.PATH,
      FAKE_GITHUB = folder,
      QUERENT_RELEASE_PAUSE = '0',
    })
    local said, asked = {}, false
    local ended
    local process = vim.system(
      { 'python3', '-I', work .. '/scripts/release-publish.py', options.version },
      {
        env = env,
        text = true,
        stdin = true,
        stdout = function(_, data)
          table.insert(said, data)
          asked = asked or table.concat(said):find('Type yes', 1, true) ~= nil
        end,
      },
      function(result)
        ended = result
      end
    )
    assert(vim.wait(60000, function()
      return asked or ended ~= nil
    end, 20), 'it neither asks nor ends')
    if asked then
      if options.meanwhile then
        options.meanwhile()
      end
      process:write((answer or 'yes') .. '\n')
    end
    process:write(nil)
    assert(vim.wait(60000, function()
      return ended ~= nil
    end, 20), 'it does not end')
    return table.concat(said) .. ended.stderr, ended.code
  end

  --- Another commit on main, as somebody else would push it.
  function its.moves()
    sh({ 'git', '-C', work, 'commit', '--quiet', '--allow-empty', '--message', 'More' })
    sh({ 'git', '-C', work, 'push', '--quiet', 'origin', 'HEAD:main' })
  end

  function its.remote(name)
    local answer = run({ 'git', '-C', origin, 'rev-parse', '--verify', '--quiet', name })
    return answer.code == 0 and vim.trim(answer.stdout) or nil
  end

  function its.file(commit, path)
    return sh({ 'git', '-C', origin, 'show', commit .. ':' .. path })
  end

  --- Nothing has been published or changed.
  function its.untouched()
    assert(its.state().releases[1].draft, 'it is published')
    assert(its.remote('refs/tags/v0.1.0') == nil, 'there is a tag')
    assert(its.remote('refs/heads/main') == its.built, 'main has moved')
  end

  return its
end

local function published(its)
  local tag = its.remote('refs/tags/v0.1.0')
  assert(tag, 'there is no tag')
  assert(not its.state().releases[1].draft)
  local main = its.remote('refs/heads/main')
  run({ 'git', '-C', its.origin, 'merge-base', '--is-ancestor', tag, main })
  assert(run({ 'git', '-C', its.origin, 'merge-base', '--is-ancestor', tag, main }).code == 0, 'main lacks the tag')
  assert(its.remote('refs/heads/release-v0.1.0') == nil, 'the branch is left over')
  local release = assert(load(its.file(tag, 'lua/querent/release.lua')))()
  assert(release.version == '0.1.0', release.version)
  assert(release.requests == 7, release.requests)
  assert(vim.deep_equal(release.sums, its.sums), vim.inspect(release.sums))
  return tag, main
end

return {
  {
    'publishing puts the sums into a commit, tags it and moves main to it',
    function()
      local its = project()
      local output, code = its.publish()
      assert(code == 0, output)
      local tag, main = published(its)
      assert(tag == main, 'the tag is not on the commit with the sums')
      assert(sh({ 'git', '-C', its.origin, 'rev-parse', tag .. '^' }) == its.built)
      local readme = its.file(tag, 'README.md')
      says(readme, "version = vim.version.range('*')")
      assert(not readme:find('There is no release yet', 1, true))
      -- The work of the user follows, and a second run has nothing left to do.
      assert(sh({ 'git', '-C', its.work, 'rev-parse', 'main' }) == main)
      output, code = its.publish()
      assert(code == 0, output)
      says(output, 'is published already')
      assert(its.remote('refs/heads/main') == main)
    end,
  },
  {
    'anything else than yes publishes nothing, and a second run goes on',
    function()
      local its = project()
      for _, answer in ipairs({ 'y', '' }) do
        local output = its.publish(answer)
        says(output, 'Not published')
        says(output, "can't be taken back")
        its.untouched()
      end
      assert(its.remote('refs/heads/release-v0.1.0'))
      local output, code = its.publish()
      assert(code == 0, output)
      published(its)
    end,
  },
  {
    'sums that are not exactly four lines of sums are refused',
    function()
      local its = project()
      local good = its.lines
      local injected = "'..os.exit()..[[  querent-aarch64-apple-darwin.tar.gz"
      local upper = good[1]:sub(1, 64):upper() .. good[1]:sub(65)
      for _, case in ipairs({
        { { good[1], good[1], good[2], good[3], good[4] }, 'twice' },
        { { injected, good[1], good[2], good[3], good[4] }, 'not the sum of a package' },
        { { good[1] .. "' .. os.exit()", good[2], good[3], good[4] }, 'not the sum of a package' },
        { { upper, good[2], good[3], good[4] }, 'not the sum of a package' },
        { { good[1]:sub(2), good[2], good[3], good[4] }, 'not the sum of a package' },
        { { good[1], good[2], good[3] }, 'has no sum for' },
        { { good[1], good[2], good[3], good[4], '' }, 'not the sum of a package' },
        { { (good[1]:gsub('^%x+', ('0'):rep(64))), good[2], good[3], good[4] }, 'has another sum than' },
      }) do
        write(its.assets .. '/SHA256SUMS', table.concat(case[1], '\n') .. '\n')
        local output, code = its.publish()
        assert(code == 1, output)
        says(output, case[2])
        its.untouched()
        assert(its.remote('refs/heads/release-v0.1.0') == nil)
      end
    end,
  },
  {
    'a package that the workflow has not built is not published',
    function()
      local its = project()
      its.state(function(state)
        state.unattested = 'querent-x86_64-unknown-linux-musl.tar.gz'
      end)
      local output, code = its.publish()
      assert(code == 1, output)
      says(output, "can't say that the release workflow has built querent-x86_64-unknown-linux-musl.tar.gz")
      its.untouched()
    end,
  },
  {
    'two drafts, a draft of an older main or an extra file stop it',
    function()
      local its = project()
      local state = its.state()
      its.state(function(s)
        s.releases[2] = vim.deepcopy(s.releases[1])
      end)
      says(its.publish(), 'there are 2 releases or drafts')
      its.state(function(s)
        s.releases = state.releases
      end)
      write(its.assets .. '/extra', 'extra')
      says(its.publish(), 'should have the four packages')
      vim.uv.fs_unlink(its.assets .. '/extra')
      its.moves()
      says(its.publish(), 'main has moved since the draft was built')
      assert(its.state().releases[1].draft)
      assert(its.remote('refs/tags/v0.1.0') == nil)
    end,
  },
  {
    'when publishing fails, a second run does it',
    function()
      local its = project()
      its.state(function(state)
        state.edit_fails = true
      end)
      local output, code = its.publish()
      assert(code == 1, output)
      says(output, 'gh release edit')
      says(output, 'bypass list')
      its.untouched()
      its.state(function(state)
        state.edit_fails = false
      end)
      output, code = its.publish()
      assert(code == 0, output)
      published(its)
    end,
  },
  {
    'when main moves right after publishing, the release is merged into it',
    function()
      local its = project()
      its.state(function(state)
        state.main_moves = true
      end)
      local output, code = its.publish()
      assert(code == 0, output)
      local tag, main = published(its)
      assert(tag ~= main)
      assert(its.file(main, 'elsewhere') == 'something else')
    end,
  },
  {
    'when main cannot be moved, a second run does it',
    function()
      local its = project()
      local hook = its.origin .. '/hooks/pre-receive'
      write(hook, '#!/bin/sh\nwhile read old new ref; do [ "$ref" = refs/heads/main ] && exit 1; done\nexit 0\n')
      vim.uv.fs_chmod(hook, tonumber('755', 8))
      local output, code = its.publish()
      assert(code == 1, output)
      says(output, 'main could not be moved')
      assert(its.remote('refs/tags/v0.1.0'))
      vim.uv.fs_unlink(hook)
      output, code = its.publish()
      assert(code == 0, output)
      local tag, main = published(its)
      assert(tag == main)
    end,
  },
  {
    'a draft that somebody has published by hand is said to be lost',
    function()
      local its = project()
      its.state(function(state)
        state.releases[1].draft = false
      end)
      sh({ 'git', '-C', its.origin, 'tag', 'v0.1.0', its.built })
      local output, code = its.publish()
      assert(code == 1, output)
      says(output, 'This version is lost, release the next one')
      assert(its.remote('refs/heads/main') == its.built)
    end,
  },
  {
    'a tag that is there already or another version of the built commit stop it',
    function()
      local its = project()
      sh({ 'git', '-C', its.origin, 'tag', 'v0.1.0', its.built })
      says(its.publish(), 'there is a tag v0.1.0 already')
      assert(its.state().releases[1].draft)
      sh({ 'git', '-C', its.origin, 'tag', '--delete', 'v0.1.0' })
      its.state(function(state)
        state.releases[1].tag_name = 'v0.2.0'
      end)
      says(its.publish('yes', { version = '0.2.0' }), 'has another version than 0.2.0')
      assert(its.remote('refs/tags/v0.2.0') == nil)
    end,
  },
  {
    'when main or the draft changes during the question, nothing is published',
    function()
      local its = project()
      local output = its.publish('yes', { meanwhile = its.moves })
      says(output, 'main has moved while you were looking')
      assert(its.state().releases[1].draft)
      assert(its.remote('refs/tags/v0.1.0') == nil)
      its = project()
      local name = its.assets .. '/querent-aarch64-apple-darwin.tar.gz'
      output = its.publish('yes', {
        meanwhile = function()
          package(name, 'aarch64-apple-darwin', 'another one')
        end,
      })
      says(output, 'the draft has changed while you were looking')
      its.untouched()
    end,
  },
  {
    'packages that were swapped, or hold a program for another system, are not published',
    function()
      local its = project()
      local arm, intel = 'querent-aarch64-apple-darwin.tar.gz', 'querent-x86_64-apple-darwin.tar.gz'
      vim.uv.fs_rename(its.assets .. '/' .. arm, its.folder .. '/aside')
      vim.uv.fs_rename(its.assets .. '/' .. intel, its.assets .. '/' .. arm)
      vim.uv.fs_rename(its.folder .. '/aside', its.assets .. '/' .. intel)
      local swapped = vim.deepcopy(its.lines)
      swapped[1] = its.sums['x86_64-apple-darwin'] .. '  ' .. arm
      swapped[2] = its.sums['aarch64-apple-darwin'] .. '  ' .. intel
      write(its.assets .. '/SHA256SUMS', table.concat(swapped, '\n') .. '\n')
      local output, code = its.publish()
      assert(code == 1, output)
      says(output, arm .. ' was built as ' .. intel)
      its.untouched()
      -- One that the workflow itself has built wrong.
      its = project()
      package(its.assets .. '/' .. arm, 'x86_64-apple-darwin', 'wrong')
      its.state(function(state)
        state.built[arm] = sum(its.assets .. '/' .. arm)
      end)
      output, code = its.publish()
      assert(code == 1, output)
      says(output, 'is not one for aarch64-apple-darwin')
      its.untouched()
    end,
  },
  {
    'a tag called origin/main does not mislead it',
    function()
      local its = project()
      its.moves()
      sh({ 'git', '-C', its.work, 'tag', 'origin/main', its.built })
      says(its.publish(), 'main has moved since the draft was built')
      assert(its.state().releases[1].draft)
    end,
  },
  {
    'a tag on another commit after publishing is an alarm, one that shows late is not',
    function()
      local its = project()
      local other = sh({ 'git', '-C', its.origin, 'commit-tree', '-m', 'Other', its.built .. '^{tree}' })
      its.state(function(state)
        state.tag_elsewhere = other
      end)
      local output, code = its.publish()
      assert(code == 1, output)
      says(output, 'and not on the release commit')
      assert(its.remote('refs/heads/main') == its.built)

      its = project()
      -- A `git` that doesn't see the tag the first three times after it is there.
      write(
        its.folder .. '/bin/git',
        ([[#!/bin/sh
if [ "$1" = ls-remote ] && [ -n "$(%s -C '%s' tag)" ] && [ "$(cat '%s/looks' 2>/dev/null | wc -l)" -lt 3 ]; then
    echo look >>'%s/looks'
    exit 0
fi
exec %s "$@"
]]):format(vim.fn.exepath('git'), its.origin, its.folder, its.folder, vim.fn.exepath('git'))
      )
      vim.uv.fs_chmod(its.folder .. '/bin/git', tonumber('755', 8))
      output, code = its.publish()
      assert(code == 0, output)
      published(its)
      assert(read(its.folder .. '/looks') == 'look\nlook\nlook\n')
    end,
  },
  {
    'only licenses that go with MIT are taken, and a notice is there for who ships none',
    function()
      local code = [[
import runpy, sys
licenses = runpy.run_path(sys.argv[1])
for expression in ["MIT", "MIT OR GPL-2.0-only", "(MIT OR Apache-2.0) AND Unicode-3.0",
                   "Apache-2.0 WITH LLVM-exception", "MIT/Apache-2.0"]:
    assert licenses["allowed"](expression), expression
for expression in ["GPL-3.0-only", "MIT AND GPL-2.0-only", "MPL-2.0", "",
                   "(GPL-2.0-only OR MIT) AND GPL-3.0-only", "MIT OR", "MIT MIT"]:
    assert not licenses["allowed"](expression), expression
for name in licenses["NOTICES"].values():
    with open(sys.argv[2] + "/" + name) as file:
        assert "Copyright (c) 2" in file.read(), name
]]
      sh({
        'python3', '-I', '-c', code, world.root .. '/scripts/release-licenses.py',
        world.root .. '/scripts/release-licenses',
      })
    end,
  },
}
