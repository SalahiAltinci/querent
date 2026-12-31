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
--- As much of it stays before and behind the place that has changed.
local AROUND = 16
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
    local is_word = not is_name and WORDS[word:lower()]
    add(word, is_word and (word == 'delete' and 'QuerentError' or 'QuerentKeyword') or nil)
    at = to + 1
  end
  add(text:sub(at))
end

--- Whether `M.show` leaves something out of a value.
local function is_long(value)
  return value:find('\n', 1, true) ~= nil or util.width(value) > LONG
end

--- The bytes of the part in which two texts differ, in both: the first one and the last one. It gets
--- larger until it has whole words, because one letter alone is easy to overlook.
local function difference(old, new)
  local least = math.min(#old, #new)
  local before = 0
  while before < least and old:byte(before + 1) == new:byte(before + 1) do
    before = before + 1
  end
  local behind = 0
  while behind < least - before and old:byte(#old - behind) == new:byte(#new - behind) do
    behind = behind + 1
  end
  -- Both have the same letters there, so one of them is enough to look at.
  while before > 0 and new:find('^%S', before) do
    before = before - 1
  end
  while behind > 0 and new:find('^%S', #new - behind + 1) do
    behind = behind - 1
  end
  if #new - behind <= before then
    -- Something is only missing in the new one, so the word before shows where.
    while before > 0 and new:find('^%s', before) do
      before = before - 1
    end
    while before > 0 and new:find('^%S', before) do
      before = before - 1
    end
  end
  return before + 1, #old - behind, #new - behind
end

--- A part of a text that begins and ends with whole letters.
local function part_of(text, from, to)
  while from > 1 and text:byte(from) and text:byte(from) >= 0x80 and text:byte(from) < 0xc0 do
    from = from - 1
  end
  while to < #text and text:byte(to + 1) >= 0x80 and text:byte(to + 1) < 0xc0 do
    to = to + 1
  end
  return text:sub(from, to), from, to
end

local function on_one_line(text)
  return (text:gsub('\r?\n', '↵'))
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
  -- The old and the new value of each column, as they are written here.
  local old, new = {}, {}
  for _, span in ipairs(statement.spans) do
    (span.isNew and new or old)[span.column] = text:sub(span.start + 1, span['end'])
  end
  for _, span in ipairs(statement.spans) do
    if span.start + 1 >= at then
      words(text:sub(at, span.start), add)
      local value = text:sub(span.start + 1, span['end'])
      local before, now = old[span.column], new[span.column]
      local from, last_old, last_new
      if before and now and (is_long(before) or is_long(now)) then
        from, last_old, last_new = difference(before, now)
      end
      if span.isNew and from and last_new >= from then
        add(value:sub(1, from - 1))
        add(value:sub(from, last_new), 'QuerentChanged')
        add(value:sub(last_new + 1))
      elseif span.isNew then
        add(value, 'QuerentChanged')
      elseif is_whole or not is_long(value) then
        add(value, 'QuerentDim')
      else
        is_shortened = true
        if from then
          -- Around the place that is different, or it couldn't be seen what the new text replaces.
          local last = math.min(last_old, from + LONG)
          local piece, first, final = part_of(value, math.max(1, from - AROUND), math.min(#value, last + AROUND))
          add((first > 1 and '…' or '') .. on_one_line(piece) .. (final < #value and '…' or '') .. SHORTENED, 'QuerentDim')
          at = span['end'] + 1
          goto continue
        end
        local line = util.shorten(value:match('^[^\r\n]*'), SHORT):gsub('…$', '')
        add(line .. '…' .. SHORTENED, 'QuerentDim')
      end
      at = span['end'] + 1
    end
    ::continue::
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
