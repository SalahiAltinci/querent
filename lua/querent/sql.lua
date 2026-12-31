--- How the question before a save shows a statement: with colors for its words, the new values
--- standing out, and old ones that nobody has to read again shortened.
local util = require('querent.util')

local M = {}

local WORDS = {}
for word in
  ([[abort and as by cast default delete from in insert into is not null on or returning rowid set
  update values where]]):gmatch('%a+')
do
  WORDS[word] = true
end

--- An old value that is longer, or that has several lines, is shortened.
local LONG = 60
local SHORT = 40
--- Behind a value of which not everything is here. A comment, because it is no part of what runs.
local SHORTENED = ' (as it was read)'

--- The parts of a text between values, with their colors.
local function words(text, add)
  local at = 1
  while at <= #text do
    local from, to = text:find('[%a_][%w_]*', at)
    if not from then
      break
    end
    if from > at then
      add(text:sub(at, from - 1))
    end
    local word = text:sub(from, to)
    -- A name in quotes or behind a point is none.
    local before = text:sub(from - 1, from - 1)
    local is_name = before:find('["`%.]') ~= nil
    add(word, not is_name and WORDS[word:lower()] and 'QuerentKeyword' or nil)
    at = to + 1
  end
  add(text:sub(at))
end

--- Whether `M.show` leaves something out of a value.
local function is_long(value)
  return value:find('\n', 1, true) ~= nil or util.width(value) > LONG
end

--- The lines of a statement, and the parts of them with a color, as `float.highlight` wants them.
--- `spans` has the places of the values in the text. With `is_whole`, nothing is left out. The last
--- result tells whether something was.
function M.show(statement, is_whole)
  local text = statement.text
  local parts = {}
  local function add(piece, group)
    if piece ~= '' then
      table.insert(parts, { piece, group })
    end
  end
  local at, is_shortened = 1, false
  for _, span in ipairs(statement.spans) do
    if span.start + 1 >= at then
      words(text:sub(at, span.start), add)
      local value = text:sub(span.start + 1, span['end'])
      if span.isNew then
        add(value, 'QuerentChanged')
      elseif is_whole or not is_long(value) then
        add(value, 'QuerentDim')
      else
        is_shortened = true
        local line = util.shorten(value:match('^[^\r\n]*'), SHORT):gsub('…$', '')
        add(line .. '…' .. SHORTENED, 'QuerentDim')
      end
      at = span['end'] + 1
    end
  end
  words(text:sub(at), add)
  local lines, marks = { '  ' }, { {} }
  for _, part in ipairs(parts) do
    -- A line break in a value shows as one, and a control character can't hide anything.
    for index, piece in ipairs(vim.split(part[1]:gsub('\r', '^M'), '\n', { plain = true })) do
      if index > 1 then
        table.insert(lines, '  ')
        marks[#lines] = {}
      end
      local start = #lines[#lines]
      lines[#lines] = lines[#lines] .. piece
      if part[2] and piece ~= '' then
        table.insert(marks[#lines], { start, #lines[#lines], part[2] })
      end
    end
  end
  return lines, marks, is_shortened
end

return M
