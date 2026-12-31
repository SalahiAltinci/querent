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
          assert(keys[entry[1]] ~= nil, place .. '.' .. entry[1] .. ' has no key')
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
}
