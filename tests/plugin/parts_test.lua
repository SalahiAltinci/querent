--- Parts that need no window.
local world = require('world')
local equal = world.equal

return {
  {
    'json keeps its digits its order and its texts when it is formatted',
    function()
      local value = require('querent.value')
      equal(
        value.format_json('{"b": 1.50, "a": [12345678901234567890, "x, \\"{y}\\""], "c": {}, "d": [ ]}'),
        table.concat({
          '{',
          '  "b": 1.50,',
          '  "a": [',
          '    12345678901234567890,',
          '    "x, \\"{y}\\""',
          '  ],',
          '  "c": {},',
          '  "d": []',
          '}',
        }, '\n')
      )
      equal(value.format_json('{"a": '), nil)
      equal(value.format_json('no json'), nil)
    end,
  },
  {
    'an unknown option is refused by its name',
    function()
      local config = require('querent.config')
      local ok, problem = pcall(config.set, { keys = { sql = { rum = 'x' } } })
      equal(ok, false)
      assert(problem:find('keys.sql.rum', 1, true), problem)
      config.set({ keys = { results = { close = 'x' } } })
      equal(config.options.keys.results.close, 'x')
      equal(config.options.keys.sql.run, '<CR>')
    end,
  },
  {
    'every key has a text and every text a key',
    function()
      local config = require('querent.config')
      local places = require('querent.keys').places
      for place, keys in pairs(config.options.keys) do
        local names = {}
        for _, entry in ipairs(places[place]) do
          names[entry[1]] = true
          -- The window with one row also has keys of the results.
          local is_known = keys[entry[1]] ~= nil or place == 'record' and config.options.keys.results[entry[1]] ~= nil
          assert(is_known, place .. '.' .. entry[1] .. ' has no key')
        end
        for name in pairs(keys) do
          assert(names[name], place .. '.' .. name .. ' has no text')
        end
      end
    end,
  },
  {
    'the help names every command and every key',
    function()
      local file = assert(io.open(world.root .. '/doc/querent.txt'))
      local help = file:read('*a')
      file:close()
      for name in pairs(require('querent.command').commands) do
        assert(help:find(':Querent ' .. name, 1, true) or help:find('}Querent ' .. name, 1, true), name)
      end
      for _, keys in pairs(require('querent.config').options.keys) do
        for name in pairs(keys) do
          assert(help:find('\n    ' .. name .. ' ', 1, true), name)
        end
      end
    end,
  },
  {
    'every color can be read in every scheme that comes with Neovim',
    function()
      local colors = require('querent.colors')
      local before = { vim.g.colors_name or 'default', vim.o.background }
      local groups = {
        QuerentTitle = colors.TEXT,
        QuerentDim = colors.LESS,
        QuerentNull = colors.TEXT,
        QuerentFloatTitle = colors.TEXT,
        QuerentFloatBorder = colors.LESS,
        QuerentKey = colors.TEXT,
        QuerentError = colors.TEXT,
        QuerentWarning = colors.TEXT,
        QuerentOutcome = colors.TEXT,
        QuerentChanged = colors.TEXT,
        QuerentNew = colors.TEXT,
        QuerentDeleted = colors.LESS,
        QuerentEditing = colors.TEXT,
        QuerentTransaction = colors.TEXT,
        QuerentProduction = colors.TEXT,
        QuerentBar = colors.TEXT,
        QuerentBarDim = colors.LESS,
        QuerentConnection = colors.TEXT,
      }
      for _, name in ipairs({ '', 'Production', 'Error', 'Open' }) do
        groups['QuerentTab' .. name] = colors.TEXT
        groups['QuerentTab' .. name .. 'Current'] = colors.TEXT
      end
      groups.QuerentTabDim, groups.QuerentTabDimCurrent = colors.LESS, colors.LESS
      for _, scheme in ipairs(vim.fn.getcompletion('', 'color')) do
        for _, background in ipairs({ 'dark', 'light' }) do
          vim.o.background = background
          vim.cmd.colorscheme(scheme)
          colors.set()
          local normal = vim.api.nvim_get_hl(0, { name = 'Normal', link = false })
          local back = normal.bg or (vim.o.background == 'light' and 0xffffff or 0x000000)
          for group, least in pairs(groups) do
            local its = vim.api.nvim_get_hl(0, { name = group, link = false })
            local contrast = colors.contrast(its.fg, its.bg or back)
            assert(
              contrast >= least,
              ('%s on %s: %s has only %.1f'):format(scheme, background, group, contrast)
            )
          end
          local float = vim.api.nvim_get_hl(0, { name = 'QuerentFloat' })
          for _, group in ipairs({ 'QuerentKey', 'QuerentWarning', 'QuerentDim', 'QuerentFloat' }) do
            local its = vim.api.nvim_get_hl(0, { name = group })
            assert(colors.contrast(its.fg, float.bg) >= colors.LESS, scheme .. ': ' .. group)
          end
          local line = vim.api.nvim_get_hl(0, { name = 'CursorLine', link = false }).bg
          local null = vim.api.nvim_get_hl(0, { name = 'QuerentNull' }).fg
          -- No color can be read well on both when the line of the cursor turns black into white.
          if line and colors.contrast(line, back) < 3 then
            assert(colors.contrast(null, line) >= colors.LESS, scheme .. ': null in the line of the cursor')
          end
          local signal = vim.api.nvim_get_hl(0, { name = 'QuerentTransaction' }).bg
          assert(
            signal ~= vim.api.nvim_get_hl(0, { name = 'QuerentTabCurrent' }).bg,
            scheme .. ': the current tab looks like an open transaction'
          )
          local current = vim.api.nvim_get_hl(0, { name = 'QuerentTabCurrent' }).bg
          local other = vim.api.nvim_get_hl(0, { name = 'QuerentTab' }).bg
          assert(colors.contrast(current, other) >= 1.2, scheme .. ': the current tab looks like the others')
        end
      end
      vim.o.background = before[2]
      vim.cmd.colorscheme(before[1])
    end,
  },
  {
    'a text is shortened and wrapped also where there is no room',
    function()
      local util = require('querent.util')
      -- A loop without an end would stop here.
      jit.off()
      debug.sethook(function()
        error('this does not end', 0)
      end, '', 50000000)
      local ok, problem = pcall(function()
        for _, room in ipairs({ 1, 0, -3 }) do
          equal(util.shorten('abc', room), '…')
          equal(util.wrap('a b', room), { 'a', 'b' })
        end
      end)
      debug.sethook()
      jit.on()
      assert(ok, problem)
    end,
  },
}
