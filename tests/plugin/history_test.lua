--- The history of statements.
local world = require('world')
local equal = world.equal

local function lines_of(path)
  local found = {}
  for line in io.lines(path) do
    if line ~= '' then
      table.insert(found, vim.json.decode(line))
    end
  end
  return found
end

--- Presses a key that runs something and waits for its end.
local function run(editor, keys, outcome)
  editor:type(keys)
  editor:sees(outcome)
  editor:is_done()
end

local function buffer_of(editor)
  return editor:lua('return table.concat(vim.api.nvim_buf_get_lines(0, 0, -1, false), "\\n")')
end

return {
  {
    'a statement of the history comes back below the one at the cursor and does not run',
    function()
      world.fill()
      local env = world.fresh_home()
      local text = 'select nope;\ndelete from t where id = 1;\n\nselect 42 as answer\n\n\n'
      local editor = world.with('shop', text, { env = env })
      run(editor, 'gg<CR>', 'column "nope" does not exist')
      run(editor, 'j<CR>', '1 row changed')
      editor:type('4Ggh')
      editor:sees('1 changed  delete from t where id = 1')
      editor:sees('failed  select nope')
      editor:type('delete')
      editor:sees_no('failed')
      editor:type('<CR>')
      editor:sees_no('Type to search')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 8')
      -- The statement before had no semicolon, so both would be one.
      equal(
        buffer_of(editor),
        'select nope;\ndelete from t where id = 1;\n\nselect 42 as answer;\n\ndelete from t where id = 1;\n\n'
      )
      equal(editor:lua('return vim.api.nvim_win_get_cursor(0)'), { 6, 0 })
      vim.wait(300)
      editor:is_done()
      equal(world.count(), 9)
      editor:type('u')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 6')
    end,
  },
  {
    'only the user can read the history, and it holds no password',
    function()
      local env, home = world.fresh_home()
      local text = 'alter role nobody_has_this password \'geheim\';\nselect 7;\n'
      local editor = world.with('shop', text, { env = env })
      run(editor, 'gg<CR>', 'does not exist')
      run(editor, 'j<CR>', '1 row,')
      local path = home .. '/history/shop.jsonl'
      equal(vim.tbl_map(function(entry)
        return entry.sql
      end, lines_of(path)), { 'select 7' })
      equal(vim.uv.fs_stat(path).mode % 512, tonumber('600', 8))
      equal(vim.uv.fs_stat(home .. '/history').mode % 512, tonumber('700', 8))
    end,
  },
  {
    'the first rows of a table and more rows are not in the history',
    function()
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select generate_series(1, 9);\n', { env = env, setup = { max_rows = 5 } })
      run(editor, 'gg<CR>', 'first 5 rows')
      editor:type('<C-w>jM')
      editor:sees('9 rows')
      equal(#lines_of(home .. '/history/shop.jsonl'), 1)
    end,
  },
  {
    'the history can be turned off for one connection and emptied',
    function()
      local env, home = world.fresh_home()
      local editor = world.with('shop', 'select 1;\nselect 2;\nselect 3;\n', { env = env })
      run(editor, 'gg<CR>', '1 row,')
      editor:command('Querent history off shop')
      editor:sees('nothing more is written down for shop')
      run(editor, 'j<CR>', '1 row,')
      local path = home .. '/history/shop.jsonl'
      equal(#lines_of(path), 1)
      editor:command('Querent history on shop')
      editor:sees('from now on')
      run(editor, 'j<CR>', '1 row,')
      equal(#lines_of(path), 2)
      editor:command('Querent history clear shop')
      editor:sees('for good')
      editor:answers('y')
      editor:sees('is empty')
      equal(vim.uv.fs_stat(path), nil)
      editor:type('gh')
      editor:sees('Nothing yet.')
    end,
  },
  {
    'a damaged line loses no other, and two Neovims write into one history',
    function()
      local env, home = world.fresh_home()
      local first = world.with('shop', 'select 11;\n', { env = env })
      run(first, '<CR>', '1 row,')
      local file = assert(io.open(home .. '/history/shop.jsonl', 'a'))
      file:write('\n{"at":1,"sql":"sel')
      file:close()
      local second = world.with('shop', 'select 22;\n', { env = env })
      run(second, '<CR>', '1 row,')
      run(first, 'x<CR>', 'syntax error')
      second:type('gh')
      second:sees('select 11')
      second:sees('select 22')
      second:sees('failed  elect 11')
    end,
  },
  {
    'several Neovims lose nothing of each other when the history begins a new file',
    function()
      local _, home = world.fresh_home()
      local script = world.file('append.lua', [[
        package.path = arg[1] .. '/lua/?.lua;' .. package.path
        local memory = require('querent.memory')
        for number = 1, 600 do
          assert(not memory.append('history/many', { who = arg[2], number = number }, 300))
          vim.wait(3)
        end
        -- Until the last look whether there are enough lines.
        vim.wait(1200)
      ]])
      local writers = {}
      for number = 1, 4 do
        writers[number] = vim.system(
          { vim.v.progpath, '--clean', '--headless', '-l', script, world.root, tostring(number) },
          { env = { XDG_STATE_HOME = vim.fs.dirname(vim.fs.dirname(home)) }, text = true }
        )
      end
      for _, writer in ipairs(writers) do
        local answer = writer:wait()
        equal(answer.code, 0, answer.stderr)
      end
      local lines = {}
      for _, name in ipairs({ 'many.jsonl.1', 'many.jsonl' }) do
        if vim.uv.fs_stat(home .. '/history/' .. name) then
          vim.list_extend(lines, lines_of(home .. '/history/' .. name))
        end
      end
      assert(#lines >= 300, #lines)
      assert(#lines < 2400, 'no line has gone')
      -- Of each one, the last lines are there without a gap.
      local expected = {}
      for _, line in ipairs(lines) do
        if expected[line.who] then
          equal(line.number, expected[line.who], 'number of ' .. line.who)
        end
        expected[line.who] = line.number + 1
      end
      equal(expected, { ['1'] = 601, ['2'] = 601, ['3'] = 601, ['4'] = 601 })
    end,
  },
  {
    'a block of oracle keeps its slash and gets no second semicolon',
    function()
      world.add_lines('orablock', {
        'kind = "oracle"',
        'host = "127.0.0.1"',
        'port = 15219',
        'database = "querent"',
        'user = "querent"',
        'password = "querent"',
      })
      local editor = world.with('orablock', 'begin\n  null;\nend;\n/\n', { env = world.fresh_home() })
      run(editor, 'gg<CR>', 'done')
      editor:type('gh')
      editor:sees('done  begin null; end;')
      editor:type('<CR>')
      editor:until_true('return vim.api.nvim_buf_line_count(0) > 4')
      equal(buffer_of(editor), 'begin\n  null;\nend;\n/\n\nbegin\n  null;\nend;')
    end,
  },
  {
    'in redis, a command comes back as a line of its own',
    function()
      world.add_lines('keys', { 'kind = "redis"', 'host = "127.0.0.1"', 'port = 63799', 'user = "default"', 'password = "querent"' })
      local editor = world.with('keys', 'exists nobody:has?this\nauth geheim\ndbsize\n', { env = world.fresh_home() })
      run(editor, 'gg<CR>', '1 row,')
      editor:type('j<CR>')
      editor:sees('failed')
      run(editor, 'j<CR>', '1 row,')
      editor:type('gggh')
      editor:sees('exists nobody:has?this')
      editor:sees('dbsize')
      editor:sees_no('auth geheim   ')
      equal(editor:lua('return #require("querent.memory").records("history/keys")'), 2)
      editor:type('exists<CR>')
      editor:until_true('return vim.api.nvim_buf_line_count(0) == 4')
      equal(buffer_of(editor), 'exists nobody:has?this\nexists nobody:has?this\nauth geheim\ndbsize')
    end,
  },
  {
    'without a file, a statement of the history goes into the console of its connection',
    function()
      local env = world.fresh_home()
      local editor = world.with('live', 'select 5;\n', { env = env })
      run(editor, '<CR>', '1 row,')
      local other = world.editor({ env = env })
      other:command('Querent history')
      other:sees('select 5')
      other:type('<CR>')
      other:sees('PRODUCTION live')
      other:until_true('return vim.b.querent == "live"')
      other:until_true('return vim.api.nvim_get_current_line() == "select 5;"')
    end,
  },
}
