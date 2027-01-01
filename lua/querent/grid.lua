--- Turns rows into aligned lines. Knows nothing of windows and of the engine.
local util = require('querent.util')

local M = {}

M.SEPARATOR = ' │ '
--- As wide as the separator.
M.CHANGED = ' │*'
M.NULL = '<null>'

local function visible(text)
  if text:find('[\r\n\t]') then
    return (text:gsub('\r?\n', '↵'):gsub('[\r\t]', ' '))
  end
  return text
end

local ENDS = { ['\n'] = '↵', ['\r'] = '', ['\t'] = '⇥', [' '] = '␣' }

--- The blanks and line breaks at the end of a text, so that one sees them, and the text without
--- them.
function M.split_end(text)
  local last = #text
  while last > 0 and text:find('^%s', last) do
    last = last - 1
  end
  local body, rest = text:sub(1, last), text:sub(last + 1):gsub('[\v\f]', ' ')
  if #rest > 6 then
    return body, rest:sub(1, 3):gsub('.', ENDS) .. '…' .. rest:sub(-2):gsub('.', ENDS)
  end
  return body, (rest:gsub('.', ENDS))
end

--- What a cell looks like in at most `limit` columns of the screen: the text, its width, and the
--- highlight group if it is not an ordinary value. A cell is a text, `vim.NIL`, or a table for a
--- value that the engine has cut, or for one that nobody has given yet, with `unset`. `shows_end`
--- makes blanks and line breaks at its end visible, also when it is too long.
function M.cell(value, limit, shows_end)
  if value == vim.NIL or value == nil then
    return M.NULL, #M.NULL, 'QuerentNull'
  elseif type(value) == 'table' and value.unset then
    return value.unset, #value.unset, 'QuerentNull'
  end
  local is_cut = type(value) == 'table'
  if shows_end and not is_cut then
    local body, rest = M.split_end(value)
    if rest ~= '' then
      body = util.shorten(visible(body), limit - util.width(rest))
      return body .. rest, util.width(body .. rest)
    end
  end
  local text = visible(is_cut and value.cut or value)
  local width = util.width(text)
  if width <= limit and not is_cut then
    return text, width
  end
  if width < limit then
    text = text .. '…'
  else
    -- Longer than what fits, so that the dots come at the end of it.
    text = util.shorten(text .. ' ', limit)
  end
  return text, util.width(text), 'cut'
end

local function pad(text, width, wanted, right)
  local space = (' '):rep(wanted - width)
  return right and space .. text or text .. space
end

--- How the rows are sorted, as one letter.
function M.arrow(order)
  return order.descending and '↓' or '↑'
end

--- - `columns`: as they come from the engine
--- - `room`: how many columns the window has
--- - `order`: by which `column` the rows are sorted, and whether `descending`, for an arrow at its name
--- - `widths`: how wide the columns are at least
function M.new(columns, room, order, widths)
  local grid = { columns = columns, widths = {}, names = {} }
  -- One column can have the whole window, such as a query plan. Several share it, but each gets
  -- enough to be of use.
  grid.limit = math.max(40, math.floor(room / math.max(1, #columns)) - 3)
  for index, column in ipairs(columns) do
    local arrow = order and order.column == index and ' ' .. M.arrow(order) or ''
    grid.names[index] = util.shorten(visible(column.name), grid.limit - util.width(arrow)) .. arrow
    grid.widths[index] = math.max(util.width(grid.names[index]), widths and widths[index] or 0)
  end
  return grid
end

--- Makes the columns as wide as these rows need. Returns whether something has changed.
function M.fit(grid, rows)
  local widths, limit = grid.widths, grid.limit
  local changed = false
  for _, row in ipairs(rows) do
    for index = 1, #widths do
      if widths[index] < limit then
        local _, width = M.cell(row[index], limit)
        if width > widths[index] then
          widths[index] = width
          changed = true
        end
      end
    end
  end
  return changed
end

--- The names of the columns as one line.
function M.header(grid)
  local cells = {}
  for index, name in ipairs(grid.names) do
    local right = grid.columns[index].kind == 'number'
    cells[index] = pad(name, util.width(name), grid.widths[index], right)
  end
  return ' ' .. table.concat(cells, M.SEPARATOR) .. ' '
end

--- One row as a line, and the parts of it that look different: first byte, last one, group.
---
--- `look` is for a row with changes: a `*` stands in front of each value of `changed`, so that one
--- sees it without colors too. The `group` is for these, or for the whole line with `all`. Of those in
--- `ends`, blanks at the end are visible.
function M.line(grid, row, look)
  look = look or {}
  local cells, marks = {}, nil
  local at = 1
  local starred = {}
  for index, column in ipairs(grid.columns) do
    local text, width, group = M.cell(row[index], grid.limit, look.ends and look.ends[index])
    local wanted = math.max(grid.widths[index], width)
    local right = column.kind == 'number'
    local start = at + (right and wanted - width or 0)
    if group then
      marks = marks or {}
      if group == 'cut' then
        table.insert(marks, { start + #text - #'…', start + #text, 'QuerentDim' })
      else
        table.insert(marks, { start, start + #text, group })
      end
    end
    cells[index] = pad(text, width, wanted, right)
    if look.changed and look.changed[index] then
      marks = marks or {}
      -- The star takes the place of a space in front: one of the cell, or that of the separator.
      if start > at then
        cells[index] = (' '):rep(wanted - width - 1) .. '*' .. text
      else
        starred[index] = true
      end
      table.insert(marks, { index == 1 and start == at and start or start - 1, start + #text, look.group })
    end
    at = at + #cells[index] + #M.SEPARATOR
  end
  local line = ' '
  for index, cell in ipairs(cells) do
    if index > 1 then
      line = line .. (starred[index] and M.CHANGED or M.SEPARATOR)
    end
    line = line .. cell
  end
  line = line .. ' '
  if look.all then
    marks = marks or {}
    table.insert(marks, { 0, #line, look.group })
  end
  return line, marks
end

--- The number of the column at a column of the screen, and where it begins there. Both count
--- from 1.
function M.column_at(grid, screen)
  local start = 2
  for index, width in ipairs(grid.widths) do
    if screen < start + width + 2 or index == #grid.widths then
      return index, start
    end
    start = start + width + 3
  end
  return 1, 2
end

function M.start_of(grid, wanted)
  local start = 2
  for index = 1, wanted - 1 do
    start = start + grid.widths[index] + 3
  end
  return start
end

--- The part of a line that a window shows that is scrolled to the right by `from` columns.
function M.slice(line, from, width)
  if from == 0 then
    return line
  end
  local parts, at = {}, 0
  for _, char in ipairs(vim.fn.split(line, '\\zs')) do
    local size = util.width(char)
    if at >= from then
      table.insert(parts, char)
    elseif at + size > from then
      -- Half of a wide character.
      table.insert(parts, (' '):rep(at + size - from))
    end
    at = at + size
    if at >= from + width then
      break
    end
  end
  return table.concat(parts)
end

return M
