--- The window with results: a tab for each, with rows that are read as they come into view.
---
--- A buffer has a line for every row from the beginning, so jumping and scrolling work as in any
--- file. Only the lines around the visible ones have text in a large result.
local arranging = require('querent.arrange')
local async = require('querent.async')
local bar = require('querent.bar')
local cell = require('querent.cell')
local client = require('querent.client')
local config = require('querent.config')
local edit = require('querent.edit')
local events = require('querent.events')
local float = require('querent.float')
local follow = require('querent.follow')
local grid = require('querent.grid')
local keys = require('querent.keys')
local parameters = require('querent.parameters')
local picker = require('querent.picker')
local plan = require('querent.plan')
local record = require('querent.record')
local bound_rows = require('querent.rows')
local sessions = require('querent.session')
local util = require('querent.util')

local M = {}

--- Lines before the first row: what the result is, and the names of the columns.
local TOP = 2
--- Rows that are read and drawn at a time.
local CHUNK = 200
--- Results up to this size are read completely in the background, so that `/` finds everything.
local SMALL = 5000
--- Chunks of one result that stay in memory.
local MOST_CHUNKS = 100
--- Lines without text that are added at a time.
local LINES = 200000
--- The engine keeps the last 20 results of a session.
local MOST_TABS = 10
local MOST_KEPT = 9
--- For `more`. The engine stops at 64 MB before that, if rows are not very short.
local MANY = 1000000
M.MANY = MANY

local decorations = vim.api.nvim_create_namespace('querent.results')

--- By the number of their buffer.
local by_buffer = {}
local numbers = 0
--- The second, small window over the top of a results window that is scrolled, by that window.
local sticky = {}

--- By window: the column of the screen and that of the table where the cursor was last, and whether
--- the user has scrolled to the side with the mouse or `zl`.
local seen = {}

local visible, stick, arrange, fill, read_on, complete, keep_columns, set_cursor, map_clicks, needs_no_row

function M.tab_of(buffer)
  return by_buffer[buffer]
end

-- Windows
--
-- One result can be in several windows, each with a row and a column of its own. A key belongs to the
-- window in which it was pressed, so nothing here takes just any window of a result: `M.window` begins
-- with the one that has the cursor, and `own_window` does the same for one result.

--- The buffer that each window has shown last.
local shown_last = {}

--- The window with results in which the cursor was last.
local last_window

--- Whether a window shows results. One that somebody has split off has no mark yet, and gets one.
local function is_ours(window)
  if not vim.api.nvim_win_is_valid(window) or util.is_float(window) then
    return false
  end
  local buffer = vim.api.nvim_win_get_buf(window)
  if by_buffer[buffer] and util.role(window) ~= 'results' then
    vim.w[window].querent = 'results'
    shown_last[window] = buffer
  end
  return util.role(window) == 'results'
end

--- The window with results in this tab page: the one with the cursor, else the one where it was last,
--- else the first.
function M.window()
  local windows = vim.api.nvim_tabpage_list_wins(0)
  for _, window in ipairs({ vim.api.nvim_get_current_win(), last_window }) do
    if vim.list_contains(windows, window) and is_ours(window) then
      return window
    end
  end
  return vim.iter(windows):find(is_ours)
end

--- The window of a result that is meant when nothing else says so, chosen in the same way. Nothing if
--- it isn't on the screen.
local function own_window(tab)
  local window = M.window()
  if window and vim.api.nvim_win_get_buf(window) == tab.buffer then
    return window
  end
  local found = vim.fn.bufwinid(tab.buffer or -1)
  return found ~= -1 and found or vim.fn.win_findbuf(tab.buffer or -1)[1]
end

M.window_of = own_window

--- The statements that have run before. What is taken goes into the file with the SQL.
local function show_history()
  require('querent.history').show()
end

--- A few words for a statement. What it reads from says more than `select`.
local function title(sql)
  local text = sql:gsub('%-%-[^\n]*', ' '):gsub('/%*.-%*/', ' ')
  text = vim.trim((text:gsub('%s+', ' ')))
  local lower = text:lower()
  local first = lower:match('^%a+') or ''
  local from = lower:match('^.-%f[%w]from%f[%W]%s+()')
  if (first == 'select' or first == 'with') and from then
    text = text:sub(from)
  elseif first == 'insert' then
    text = text:gsub('^%a+%s+[iI][nN][tT][oO]%s+([^%s(]+).*', 'insert %1')
  elseif first == 'delete' then
    text = text:gsub('^%a+%s+[fF][rR][oO][mM]%s+', 'delete ')
  end
  return util.shorten(text, 24)
end

--- With the values that it ran with, because nothing else tells such tabs apart. `instead` is the tab
--- whose statement runs again.
local function title_with(statement, instead)
  if instead and instead.sql == statement.text then
    return instead.title
  elseif statement.title then
    return statement.title
  elseif statement.plan then
    return (statement.plan == 'shown' and 'plan: ' or 'measured: ') .. title_with(statement.explains)
  elseif not statement.values then
    return title(statement.text)
  end
  local values = vim.tbl_map(function(its)
    return util.one_line(parameters.shown(its.typed))
  end, statement.values)
  local words = vim.split(title(statement.source), ' ')
  local first = vim.list_contains({ 'insert', 'delete', 'update' }, words[1]) and words[2] and words[1] .. ' ' .. words[2]
    or words[1]
  return util.shorten(first, 18) .. ' … ' .. util.shorten(table.concat(values, ', '), 20)
end

--- As `util.set_lines`. A buffer counts as changed only while it has changes that aren't saved, so
--- that Neovim asks about these and nothing else.
local function set_lines(tab, first, last, lines)
  -- While the user deletes the buffer, an answer can still arrive. Writing would bring it back.
  if vim.api.nvim_buf_is_loaded(tab.buffer) then
    util.set_lines(tab.buffer, first, last, lines)
    vim.bo[tab.buffer].modified = tab.unsaved > 0
  end
end

--- How many rows there are to see, with those that aren't in the database yet.
local function height(tab)
  return tab.kind == 'rows' and tab.count + edit.new_rows(tab) or 0
end

--- The line of a row.
function M.line_of(number)
  return TOP + number
end

-- Text of the lines

--- The first line while a value is being changed: which one, and what the keys do.
local function info_of_editing(tab, room)
  local its = tab.editing
  local column = tab.grid.columns[its.column]
  local name = (' %s '):format(column.name)
  local text = name .. ' ' .. column.type .. (its.rows > 1 and (' · in %s'):format(util.many(its.rows, 'row')) or '')
  tab.info = { { 0, #name, 'QuerentTitle' }, { #name, #text, 'QuerentInfo' } }
  tab.hints = {}
  local start = #text
  text = text .. '    ' .. cell.ways_in(its.ways or { { '', 1 } }, room - util.width(text) - 4)
  table.insert(tab.info, { start, #text, 'QuerentKey' })
  return text
end

--- How to get to the window from where the cursor is, or nothing if it is there.
local function way_here(tab)
  local window = vim.fn.bufwinid(tab.buffer or -1)
  if window == -1 or vim.api.nvim_get_current_buf() == tab.buffer or util.is_float(0) then
    return nil
  end
  local is_last = vim.fn.win_getid(vim.fn.winnr('$')) == window
  return is_last and 'Ctrl-W b' or 'Ctrl-W w'
end

--- The table to which the value under the cursor leads, for the hints.
local function target_here(tab)
  local at = tab.at.last
  if not config.options.hints or tab.kind ~= 'rows' or not tab.origin or not at or way_here(tab) then
    return nil
  end
  return record.target(tab, at.column)
end

--- The first line of a result. `is_short`: it doesn't fit otherwise.
local function info(tab, is_short)
  -- All windows of a result share this line, so it has to fit into the smallest.
  local all_room = vim.o.columns - 1
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer or -1)) do
    all_room = util.is_float(window) and all_room or math.min(all_room, vim.api.nvim_win_get_width(window) - 1)
  end
  if tab.editing then
    return info_of_editing(tab, all_room)
  end
  local parts = {}
  if tab.kind == 'error' then
    table.insert(parts, tab.cancelled and 'cancelled' or tab.is_unknown and 'nobody knows whether it worked' or 'failed')
  elseif tab.plan then
    table.insert(parts, tab.plan == 'shown' and 'planned, not run' or 'measured')
    if tab.truncated then
      table.insert(parts, 'too long to be all here')
    end
  elseif tab.kind == 'rows' then
    if tab.truncated and is_short then
      local key = tab.class == 'read' and not tab.many and keys.first('results', 'more')
      table.insert(
        parts,
        ('first %s%s'):format(
          util.many(tab.count, 'row'),
          key and (' (%s gets more)'):format(key) or tab.many and ', no room for more' or ', not all'
        )
      )
    elseif tab.truncated then
      local key = tab.class == 'read' and not tab.many and keys.first('results', 'more')
      table.insert(
        parts,
        ('first %s, there are more%s'):format(
          util.many(tab.count, 'row'),
          key and (' (%s gets them)'):format(key) or tab.many and ', for which there is no room' or ''
        )
      )
    else
      table.insert(parts, arranging.count(tab) or util.many(tab.count, 'row'))
    end
    vim.list_extend(parts, arranging.parts(tab, is_short))
    if tab.lines < tab.count then
      table.insert(parts, ('%s of them are here'):format(util.count(tab.lines)))
    end
    if tab.unsaved > 0 then
      table.insert(parts, edit.summary(tab) .. ', not saved')
    end
    if tab.is_outdated then
      table.insert(parts, tab.is_outdated)
    end
    if tab.affected and tab.class ~= 'read' then
      table.insert(parts, util.many(tab.affected, 'row') .. ' changed')
    end
    if tab.searched and tab.count > SMALL then
      table.insert(parts, '/ finds only rows that you have seen')
    end
  elseif tab.affected then
    table.insert(
      parts,
      util.many(tab.affected, 'row') .. ' changed' .. (tab.undone and ', and undone again' or '')
    )
  else
    table.insert(parts, 'done')
  end
  if tab.was_cancelled then
    table.insert(parts, 1, 'cancelled')
  end
  if tab.elapsed and not is_short then
    table.insert(parts, util.duration(tab.elapsed))
  end
  if tab.of then
    table.insert(parts, ('statement %d of %d'):format(tab.of[1], tab.of[2]))
  end
  if #tab.notices > 0 then
    -- They are on the screen already if there are no rows.
    local key = tab.kind == 'rows' and keys.first('results', 'messages')
    table.insert(
      parts,
      util.many(#tab.notices, 'message') .. (key and (' (%s)'):format(key) or '')
    )
  end
  if tab.renewed then
    table.insert(parts, tab.renewed)
  end
  local name = (tab.production and ' PRODUCTION %s ' or ' %s '):format(tab.connection)
  -- What the engine does by itself is over soon, and nothing can cancel it.
  local cancel = (tab.is_saving or tab.is_awaited) and keys.first('results', 'cancel')
  local order = (tab.is_saving or tab.is_awaited) and tab.session.order
  local busy = order and order.cancelled and '    cancelling…'
    or (tab.is_saving or tab.is_arranging)
      and ('    %s%s'):format(tab.is_arranging or 'saving…', cancel and ('  %s cancels it'):format(cancel) or '')
    or ''
  local way, help, save = way_here(tab), keys.first('results', 'help'), keys.first('results', 'save') or ':w'
  --- What is worth more than the end of a long line.
  local least = busy
  if busy == '' and config.options.hints then
    least = way and ('    %s goes here'):format(way)
      or tab.unsaved > 0 and ('    %s saves'):format(save)
      or help and ('    %s keys'):format(help)
      or ''
  end
  -- So is how to get fewer rows, or all of them again, compared to the long words.
  local wanted = ''
  if least ~= '' and busy == '' and not way and tab.unsaved == 0 and tab.kind == 'rows' and arranging.can_filter(tab) then
    local is_filtered = arranging.is_filtered(tab)
    local key = keys.first('results', is_filtered and 'all_rows' or 'filter')
    wanted = key and ('  %s %s'):format(key, is_filtered and 'all rows' or 'filter') or ''
  end
  if is_short then
    -- The end of a condition goes for what the keys do, but not most of it.
    local rests = busy ~= '' and { busy } or way and { '' } or { least .. wanted, least, '' }
    local whole = parts
    for _, rest in ipairs(rests) do
      local does_fit
      parts, does_fit = arranging.fit(whole, all_room - util.width(name .. ' ' .. rest))
      if does_fit then
        break
      end
    end
  end
  local text = name .. ' ' .. table.concat(parts, ' · ')
  while is_short and busy ~= '' and #parts > 1 and util.width(text .. busy) > all_room do
    -- How to cancel is worth more than what the rows are.
    table.remove(parts)
    text = name .. ' ' .. table.concat(parts, ' · ')
  end
  if not is_short and util.width(text .. least .. wanted) > all_room then
    return info(tab, true)
  end
  tab.info = {
    { 0, #name, tab.production and 'QuerentProduction' or 'QuerentTitle' },
    { #name, #text, tab.kind == 'error' and 'QuerentError' or 'QuerentInfo' },
  }
  tab.target = target_here(tab)
  tab.hints = { arranging.hint(tab, name .. ' ', parts) }
  if busy ~= '' then
    local start = #text
    text = text .. busy
    table.insert(tab.info, { start, #text, 'QuerentKey' })
  elseif config.options.hints then
    local shown = {}
    if way then
      shown = util.width(text .. least) <= all_room and { { vim.trim(least) } } or {}
    else
      for _, hint in ipairs(
        tab.unsaved > 0
            and {
              { keys.first('results', 'save') and 'save' or ':w', 'saves' },
              { 'undo', 'undoes' },
              { 'help', 'keys' },
            }
          or tab.kind == 'rows' and {
            { 'back', 'back' },
            tab.target and { 'follow', 'goes to ' .. util.shorten(util.one_line(tab.target), 18) } or { 'open', 'whole value' },
            { 'record', 'whole row' },
            { 'edit', 'change' },
            { 'new_row', 'add a row' },
            { 'sort', 'sort' },
            { 'filter', 'filter' },
            { 'all_rows', 'all rows' },
            { 'next_cell', 'next column' },
            { 'copy', 'copy' },
            { 'help', 'keys' },
          }
          or tab.kind == 'plan' and { { 'back', 'back' }, { 'copy', 'copy' }, { 'help', 'keys' } }
          or { { 'back', 'back' }, { 'help', 'keys' } }
      ) do
        local key = hint[1] == ':w' and ':w' or keys.first('results', hint[1])
        -- Only where it is certain that it works.
        local works = ({
          back = function()
            return tab.from ~= nil
          end,
          edit = edit.is_editable,
          new_row = edit.only_adds,
          sort = arranging.can_sort,
          filter = arranging.can_filter,
          all_rows = arranging.is_filtered,
          save = edit.can_save,
          [':w'] = edit.can_save,
        })[hint[1]]
        if key and (not works or works(tab)) then
          table.insert(shown, { key .. ' ' .. hint[2], hint[1] })
        end
      end
      if tab.is_keys and shown[1] then
        shown[1][1] = shown[1][1]:gsub('whole value', 'its value')
      end
      -- What tells about all the others is the last to go.
      local room = all_room - util.width(text) - 4
      local function needed()
        local sum = 0
        for _, hint in ipairs(shown) do
          sum = sum + util.width(hint[1]) + 2
        end
        return sum - 2
      end
      for _, name in ipairs({ 'next_cell', 'record', 'copy', 'open', 'sort', 'edit', 'follow', 'filter', 'all_rows', 'undo', 'back', 'help', 'save' }) do
        if needed() > room then
          shown = vim.tbl_filter(function(hint)
            return hint[2] ~= name
          end, shown)
        end
      end
    end
    for index, hint in ipairs(shown) do
      text = text .. (index > 1 and '  ' or '    ')
      local start = #text
      text = text .. hint[1]
      table.insert(tab.info, { start, #text, 'QuerentDim' })
      if hint[2] then
        table.insert(tab.hints, { util.width(text:sub(1, start)), util.width(text), hint[2] })
      end
    end
  end
  return text
end

--- Writes the first line again.
local function show_info(tab)
  if vim.api.nvim_buf_is_valid(tab.buffer) and not tab.closed then
    set_lines(tab, 0, 1, { info(tab) })
    for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
      stick(window)
    end
    record.update(tab)
  end
end

M.show_info = show_info

local function notice_lines(notices)
  local lines = {}
  for _, notice in ipairs(notices) do
    vim.list_extend(lines, util.quoted(('%s: %s'):format(notice.severity, notice.message)))
    for _, more in ipairs({ { 'Detail', notice.detail }, { 'Hint', notice.hint } }) do
      if more[2] and more[2] ~= vim.NIL then
        vim.list_extend(lines, util.quoted(('  %s: %s'):format(more[1], more[2])))
      end
    end
  end
  return lines
end

-- Rows

--- Makes the columns wide enough for these rows, and writes their names again if that changes them.
local function fit(tab, rows)
  if grid.fit(tab.grid, rows) then
    tab.layout = tab.layout + 1
    -- Lines that aren't drawn again yet still have the widths of before.
    tab.layouts[tab.layout] = vim.deepcopy(tab.grid.widths)
    set_lines(tab, 1, 2, { grid.header(tab.grid) })
    for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
      stick(window)
    end
  end
end

--- Writes the rows of a chunk into their lines.
local function draw(tab, index)
  local rows = tab.chunks[index]
  if not rows or not vim.api.nvim_buf_is_valid(tab.buffer) then
    return
  end
  local lines, looks = {}, {}
  local first = (index - 1) * CHUNK
  if tab.edits then
    local with_changes = {}
    for number, row in ipairs(rows) do
      with_changes[number], looks[number] = edit.shown(tab, first + number, row)
    end
    rows = with_changes
  end
  fit(tab, rows)
  for number, row in ipairs(rows) do
    lines[number], tab.marks[first + number] = grid.line(tab.grid, row, looks[number])
    tab.signs[first + number] = looks[number]
  end
  keep_columns(tab, first + 1, first + #rows, function()
    set_lines(tab, TOP + first, TOP + first + #rows, lines)
    tab.drawn[index] = tab.layout
  end)
end

--- Writes the rows that aren't in the database yet, behind the others.
local function draw_new(tab)
  if tab.lines < tab.count then
    -- The others are still on their way, and nobody can add one before.
    return
  end
  local rows, looks, lines = {}, {}, {}
  for number in pairs(tab.signs) do
    if number > tab.count then
      tab.signs[number] = nil
    end
  end
  for number = 1, edit.new_rows(tab) do
    rows[number], looks[number] = edit.shown(tab, tab.count + number)
  end
  fit(tab, rows)
  for number, row in ipairs(rows) do
    lines[number], tab.marks[tab.count + number] = grid.line(tab.grid, row, looks[number])
    tab.signs[tab.count + number] = looks[number]
  end
  if height(tab) == 0 then
    lines = { ' No rows.' }
  end
  keep_columns(tab, tab.count + 1, math.huge, function()
    set_lines(tab, TOP + tab.count, -1, lines)
    tab.drawn_new = tab.layout
  end)
end

--- Forgets the chunks that are farthest away from `index`.
local function forget_far(tab, index)
  local loaded = vim.tbl_keys(tab.chunks)
  if #loaded <= MOST_CHUNKS then
    return
  end
  table.sort(loaded, function(one, other)
    return math.abs(one - index) > math.abs(other - index)
  end)
  for number = 1, #loaded - MOST_CHUNKS do
    local far = loaded[number]
    local first, blank = (far - 1) * CHUNK, {}
    for row = 1, #tab.chunks[far] do
      blank[row] = ''
      tab.marks[first + row] = nil
    end
    set_lines(tab, TOP + first, TOP + first + #blank, blank)
    tab.chunks[far], tab.drawn[far] = nil, nil
  end
end

--- Reads the rows of a chunk that aren't here yet. Has to be called with `async.go`.
local function load(tab, index)
  if tab.chunks[index] or tab.loading[index] or tab.gone then
    return
  end
  tab.loading[index] = true
  local id, loading, chunks = tab.id, tab.loading, tab.chunks
  local first = (index - 1) * CHUNK
  local wanted = math.min(CHUNK, tab.count - first)
  local rows = {}
  while #rows < wanted do
    -- Large rows come in smaller portions.
    local answer, err = client.request('querent/rows', {
      result = tab.id,
      offset = first + #rows,
      limit = wanted - #rows,
    }, { quiet = true })
    if tab.id ~= id then
      -- The rows were saved meanwhile, and all of them come again.
      return
    elseif not answer or #answer.rows == 0 then
      loading[index] = nil
      if not tab.gone and not tab.closed then
        tab.gone = true
        util.warn('the other rows can\'t be read: ' .. (err and err.message or 'there are none'))
      end
      return
    end
    vim.list_extend(rows, answer.rows)
  end
  loading[index] = nil
  if not tab.closed then
    chunks[index] = rows
  end
end

--- Brings the lines up to date that are on the screen, and those right above and below.
function visible(tab)
  if tab.kind ~= 'rows' or height(tab) == 0 or tab.closed then
    return
  end
  if tab.drawn_new ~= tab.layout and edit.new_rows(tab) > 0 then
    draw_new(tab)
  end
  for _, window in ipairs(tab.count > 0 and vim.fn.win_findbuf(tab.buffer) or {}) do
    -- Unlike `getwininfo`, this knows where the window goes after the cursor has just moved.
    local top = vim.fn.line('w0', window)
    local first = math.max(1, top - TOP - 40)
    local last = math.min(tab.count, top + vim.api.nvim_win_get_height(window) - TOP + 40)
    local from, to = math.floor((first - 1) / CHUNK) + 1, math.floor((math.max(last, 1) - 1) / CHUNK) + 1
    for index = from, to do
      if tab.chunks[index] then
        if tab.drawn[index] ~= tab.layout then
          draw(tab, index)
        end
      elseif not tab.loading[index] then
        async.go(function()
          load(tab, index)
          if tab.chunks[index] then
            draw(tab, index)
            forget_far(tab, index)
            visible(tab)
          end
        end)
      end
    end
  end
end

--- Reads and draws what isn't on the screen, a little at a time.
function complete(tab)
  if tab.completing or tab.count == 0 then
    return
  end
  tab.completing = true
  async.go(function()
    local last = math.ceil(tab.count / CHUNK)
    local again = true
    while again and not tab.closed do
      again = false
      for index = 1, last do
        if tab.closed then
          break
        end
        if not tab.chunks[index] and tab.count <= SMALL and not tab.gone then
          load(tab, index)
          again = true
        end
        if tab.chunks[index] and tab.drawn[index] ~= tab.layout then
          draw(tab, index)
          again = true
          async.sleep(1)
        end
      end
    end
    tab.completing = false
  end)
end

--- Draws all rows with changes, after one has changed.
function M.draw_changes(tab)
  -- Every key ends the selection itself before it changes something. This comes from elsewhere.
  M.end_selection(tab)
  local chunks = {}
  for _, state in ipairs({ tab.edits or {}, tab.drawn_edits or {} }) do
    for _, rows in ipairs({ state.cells or {}, state.deleted or {} }) do
      for row in pairs(rows) do
        chunks[math.floor((row - 1) / CHUNK) + 1] = true
      end
    end
  end
  tab.drawn_edits = tab.edits and { cells = vim.deepcopy(tab.edits.cells), deleted = vim.deepcopy(tab.edits.deleted) }
  for index in pairs(chunks) do
    draw(tab, index)
  end
  draw_new(tab)
  show_info(tab)
  -- A value that is wider than its column moves all others.
  visible(tab)
  complete(tab)
  bar.redraw()
end

--- The rows, for whoever has to read them again.
local function row_at(tab, number)
  local chunk = tab.chunks[math.floor((number - 1) / CHUNK) + 1]
  return chunk and chunk[(number - 1) % CHUNK + 1]
end

M.cells = row_at

-- Where a cursor is
--
-- The columns get wider with their values, and then everything behind them moves. So a cursor belongs to
-- a row, a column by its number, and a letter of the value, and never to a place on the screen. All
-- lines of rows are written by `draw` and `draw_new`, and both go through `keep_columns`.

--- The widths with which the line of a row was drawn, or nothing if it has no text yet.
local function widths_of(tab, row)
  if row < 1 then
    return tab.grid.widths
  elseif row > tab.count then
    return tab.layouts[tab.drawn_new or -1]
  end
  return tab.layouts[tab.drawn[math.floor((row - 1) / CHUNK) + 1] or -1]
end

local function line_text(tab, row)
  return vim.api.nvim_buf_get_lines(tab.buffer, M.line_of(row) - 1, M.line_of(row), false)[1] or ''
end

--- What stands before a number, which is at the right of its cell.
local function pad_of(tab, column, text)
  return tab.grid.columns[column].kind == 'number' and #text:match('^ *%*?') or 0
end

--- Where the cursor of a window is: the `row` and the `column` by their numbers, how many `letters` of
--- the value are before it, and the `start` of the column in the line, on the screen and as a `byte`.
local function place_in(window, tab)
  local cursor = vim.api.nvim_win_get_cursor(window)
  local row = cursor[1] - TOP
  local widths, line = widths_of(tab, row), line_text(tab, row)
  if not widths or line == '' or #widths ~= #tab.grid.widths then
    -- The text is still to come. It is the column in which the cursor was before.
    local kept = tab.at[window] or tab.at.last or { column = 1, letters = 0 }
    return { row = row, column = kept.column, letters = kept.letters, start = grid.start_of(tab.grid, kept.column), byte = 1 }
  end
  local its = { widths = widths }
  local column, start = grid.column_at(its, vim.fn.virtcol({ cursor[1], cursor[2] + 1 }, 0, window))
  local byte = math.max(1, vim.fn.virtcol2col(window, cursor[1], start))
  local before = line:sub(byte, cursor[2])
  before = before:sub(pad_of(tab, column, before) + 1)
  return { row = row, column = column, letters = vim.fn.strchars(before), start = start, byte = byte }
end

--- Puts the cursor of a window on a letter of a value, or on the last one if there are fewer now. In a
--- line without text it gets there once the text comes.
function set_cursor(window, tab, row, column, letters)
  column = math.max(1, math.min(column, #tab.grid.widths))
  tab.at[window] = { row = row, column = column, letters = letters or 0 }
  tab.at.last = tab.at[window]
  local number, widths, line = M.line_of(row), widths_of(tab, row), line_text(tab, row)
  local at = 0
  if widths and line ~= '' then
    local start = grid.start_of({ widths = widths }, column)
    local byte = math.max(1, vim.fn.virtcol2col(window, number, start))
    at = byte - 1
    if (letters or 0) > 0 then
      local last = vim.fn.virtcol2col(window, number, start + widths[column])
      local text = line:sub(byte, last - 1)
      local pad = pad_of(tab, column, text)
      text = text:sub(pad + 1):gsub(' *$', '')
      local most = math.max(0, vim.fn.strchars(text) - 1)
      at = at + pad + math.max(0, vim.fn.byteidxcomp(text, math.min(letters, most)))
    end
  end
  local before = vim.api.nvim_win_get_cursor(window)
  if before[1] ~= number or before[2] ~= at then
    vim.api.nvim_win_set_cursor(window, { number, at })
  end
  record.update(tab)
end

local SELECT_AGAIN = 'the rows have changed, please select again'

--- Whether a selection has just ended, and nobody has said so yet.
local has_ended = false

--- Ends the selection in the rows of a tab, because they are about to change. A selection belongs to the
--- rows that were there when it was made: Neovim would only move the end with the cursor, and between
--- both ends other rows can have come and gone. What somebody types right behind it was meant for the
--- selection, so it does nothing.
local function end_selection(tab)
  local mode = vim.api.nvim_get_mode().mode
  if vim.api.nvim_get_current_buf() ~= tab.buffer or not mode:find('^[vVsS\22\19]') then
    return
  end
  util.leave_selection()
  util.swallow()
  keys.stop_reading()
  has_ended = true
  vim.schedule(function()
    -- Unless `with_selection` has said it together with something else.
    if has_ended then
      has_ended = false
      util.say(SELECT_AGAIN)
    end
  end)
end

M.end_selection = end_selection

--- A message about what has changed the rows, and that a selection has ended with it.
function M.with_selection(text)
  if has_ended then
    has_ended = false
    return text:gsub('%.$', '') .. '. ' .. util.sentence(SELECT_AGAIN)
  end
  return text
end

--- Writes lines of rows, from `first` to `last`, and keeps each cursor in there in its column.
function keep_columns(tab, first, last, write)
  local places = {}
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
    local row = vim.api.nvim_win_get_cursor(window)[1] - TOP
    if row >= math.max(1, first) and row <= last then
      places[window] = place_in(window, tab)
      places[window].widths = widths_of(tab, row)
    end
  end
  write()
  for window, place in pairs(places) do
    -- A new row can be gone.
    local row = math.min(place.row, height(tab))
    if place.widths and place.widths ~= widths_of(tab, row) and not vim.api.nvim_get_mode().mode:find('^V') then
      -- The letters that were selected are in another place now.
      end_selection(tab)
    end
    if row >= 1 then
      set_cursor(window, tab, row, place.column, place.letters)
      arrange(window, tab)
    end
  end
  record.update(tab)
end

--- What a window has under its cursor, for when its rows are replaced: the row, bound, and the column.
--- `goes_first`: without that row, the cursor goes to the first one, and not to the same line.
local function hold_place(window, tab)
  local place = place_in(window, tab)
  if place.row < 1 or place.row > height(tab) then
    return nil
  end
  place.new = tab.edits and tab.edits.new or {}
  place.at = bound_rows.bind(tab, place.row)
  place.cursor = vim.api.nvim_win_get_cursor(window)
  place.left = vim.fn.getwininfo(window)[1].leftcol
  return place
end

--- Finds the rows under the cursors of all windows with a tab in a new result, so that each cursor
--- stays on its row and not on its line. Whoever moves meanwhile is followed. Has to be called with
--- `async.go`, and what replaces the rows has to come right after it, without another wait. With
--- `is_arranged`, the rows have another order or are only some, because the user wanted that.
local function find_places(tab, result)
  local places
  for _ = 1, 5 do
    places = {}
    for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
      local place = hold_place(window, tab)
      if place then
        place.goes_first = result.is_arranged
        -- Whoever sorts wants to see what is first.
        place.found = not result.is_sorted and bound_rows.look_up(place.at, result) or nil
        places[window] = place
      end
    end
    local is_still = true
    for window, place in pairs(places) do
      is_still = is_still
        and vim.api.nvim_win_is_valid(window)
        and vim.deep_equal(vim.api.nvim_win_get_cursor(window), place.cursor)
    end
    if is_still then
      break
    end
  end
  return places
end

--- Puts the cursor of a window back. Where the row isn't there any more, or can't be told, it stays on
--- its line, and what somebody types at this moment does nothing: it was meant for another row.
local function put_back(window, tab, place)
  local row = place.found or place.goes_first and 1 or math.max(1, math.min(place.row, height(tab)))
  if height(tab) == 0 then
    return
  end
  M.go_to_row(tab, row, window)
  if row <= vim.api.nvim_buf_line_count(tab.buffer) - TOP then
    seen[window] = nil
    set_cursor(window, tab, row, place.column, place.letters)
    if place.goes_first then
      -- Whoever has clicked on a name finds it in the same place for the next click, if all of it fits.
      vim.api.nvim_win_call(window, function()
        vim.fn.winrestview({ leftcol = place.left })
      end)
      local start = grid.start_of(tab.grid, place.column)
      local last = start + tab.grid.widths[place.column] - 1
      local room = vim.api.nvim_win_get_width(window) - 1
      seen[window] = { is_dragged = start > place.left and last <= place.left + room }
    end
    arrange(window, tab)
  end
  -- Without a key nothing can be changed there, and other keys do no harm.
  local has_key = #(place.at.positions or {}) > 0
  -- While a key is held back, nothing else was typed.
  local is_sure = place.goes_first and util.is_holding()
  if not place.found and has_key and not is_sure and window == vim.api.nvim_get_current_win() then
    util.swallow(edit.say_changed, function(typed)
      return needs_no_row(tab, typed)
    end)
  end
end

-- What stays at the top

local function close_sticky(window)
  local over = sticky[window]
  sticky[window] = nil
  if over then
    pcall(vim.api.nvim_win_close, over.window, true)
    pcall(vim.api.nvim_buf_delete, over.buffer, { force = true })
  end
end

--- Scrolls a window to the side only as far as the column under the cursor needs, and not at all when
--- the whole table fits. So the key at the left stays on the screen for as long as it can.
--- `is_moved`: the cursor has just gone somewhere.
function arrange(window, tab, is_moved)
  if tab.kind ~= 'rows' or tab.editing or not vim.api.nvim_win_is_valid(window) then
    -- The window of a value lies over its place.
    return
  end
  vim.api.nvim_win_call(window, function()
    -- One column of the screen is for the marks of the rows.
    local room = vim.api.nvim_win_get_width(window) - 1
    local left, cursor = vim.fn.winsaveview().leftcol, vim.fn.virtcol('.')
    local place = place_in(window, tab)
    local column, start = place.column, place.start
    local last = #tab.grid.widths
    local before = seen[window] or {}
    local is_dragged = before.is_dragged
    if is_moved and before.cursor and before.cursor ~= cursor then
      -- Scrolling takes the cursor along at the edge of the window, which no other key does.
      is_dragged = before.cursor <= left and cursor <= left + 2
        or before.cursor > left + room and cursor >= left + room - 1
    end
    seen[window] = { cursor = cursor, column = column, is_dragged = is_dragged }
    local wanted = left
    if grid.start_of(tab.grid, last) + tab.grid.widths[last] - 1 <= room then
      wanted = 0
    elseif not is_dragged and not (is_moved and before.column == column) then
      wanted = math.max(0, math.min(start - 2, start + tab.grid.widths[column] - 1 - room))
    end
    -- Where the cursor can't be seen, Neovim would scroll again.
    wanted = math.max(cursor - room, math.min(wanted, cursor - 1))
    if wanted ~= left then
      vim.fn.winrestview({ leftcol = wanted })
    end
  end)
end

--- Shows the first two lines over a window in which they have scrolled away.
function stick(window)
  local tab = vim.api.nvim_win_is_valid(window) and by_buffer[vim.api.nvim_win_get_buf(window)]
  local place = tab and tab.kind == 'rows' and vim.fn.getwininfo(window)[1]
  if not place or (place.topline == 1 and place.leftcol == 0) or place.height < TOP + 2 then
    close_sticky(window)
    return
  end
  local width = vim.api.nvim_win_get_width(window)
  local over = sticky[window]
  if over and not vim.api.nvim_win_is_valid(over.window) then
    close_sticky(window)
    over = nil
  end
  local where = {
    relative = 'win',
    win = window,
    row = 0,
    col = 0,
    width = width,
    height = TOP,
    focusable = false,
    style = 'minimal',
    border = 'none',
    zindex = 20,
  }
  if not over then
    local buffer = vim.api.nvim_create_buf(false, true)
    over = { buffer = buffer }
    sticky[window] = over
    over.window = vim.api.nvim_open_win(buffer, false, vim.tbl_extend('force', where, { noautocmd = true }))
    vim.wo[over.window].winhighlight = 'NormalFloat:Normal'
    vim.wo[over.window].wrap = false
  elseif over.width ~= width then
    vim.api.nvim_win_set_config(over.window, where)
  end
  over.width = width
  local top = vim.api.nvim_buf_get_lines(tab.buffer, 0, TOP, false)
  -- Behind the column for the marks of the rows.
  local names = ' ' .. grid.slice(top[2], place.leftcol, width - 1)
  names = names .. (' '):rep(width - util.width(names))
  vim.api.nvim_buf_set_lines(over.buffer, 0, -1, false, { ' ' .. top[1], names })
  vim.api.nvim_buf_clear_namespace(over.buffer, decorations, 0, -1)
  local first = vim.tbl_map(function(part)
    return { part[1] == 0 and 0 or part[1] + 1, part[2] + 1, part[3] }
  end, tab.info)
  local marks = { first, { { 0, #names, 'QuerentHeader' } } }
  for line, parts in ipairs(marks) do
    for _, part in ipairs(parts) do
      vim.api.nvim_buf_set_extmark(over.buffer, decorations, line - 1, part[1], {
        end_col = part[2],
        hl_group = part[3],
      })
    end
  end
end

--- What stands in front of a line and doesn't scroll to the side: the mark of a row with changes.
--- Neovim calls this for each line that it draws.
function M.sign()
  local tab = by_buffer[vim.api.nvim_get_current_buf()]
  if not tab or vim.v.virtnum ~= 0 then
    return ' '
  elseif vim.v.lnum == 1 then
    return ('%%#%s# '):format(tab.info and tab.info[1] and tab.info[1][3] or 'Normal')
  elseif vim.v.lnum == TOP then
    return '%#QuerentHeader# '
  end
  local look = tab.signs and tab.signs[vim.v.lnum - TOP]
  return look and look.mark and ('%%#%s#%s'):format(look.sign or look.group, look.mark) or ' '
end

local function paint(_, _, buffer, row)
  local tab = by_buffer[buffer]
  if not tab then
    return
  end
  local function mark(from, to, group)
    vim.api.nvim_buf_set_extmark(buffer, decorations, row, from, {
      end_col = to,
      hl_group = group,
      ephemeral = true,
      strict = false,
    })
  end
  if row == 0 then
    for _, part in ipairs(tab.info or {}) do
      mark(part[1], part[2], part[3])
    end
  elseif tab.kind ~= 'rows' then
    if tab.error_lines and row <= tab.error_lines then
      mark(0, #vim.api.nvim_buf_get_lines(buffer, row, row + 1, false)[1], 'QuerentError')
    end
  elseif row == 1 then
    mark(0, #vim.api.nvim_buf_get_lines(buffer, 1, 2, false)[1], 'QuerentHeader')
  else
    local line = vim.api.nvim_buf_get_lines(buffer, row, row + 1, false)[1] or ''
    local at = 1
    while true do
      local from, to = line:find('│', at, true)
      if not from then
        break
      end
      mark(from - 1, to, 'QuerentLine')
      at = to + 1
    end
    for _, part in ipairs(tab.marks[row - TOP + 1] or {}) do
      mark(part[1], part[2], part[3])
    end
  end
end

vim.api.nvim_set_decoration_provider(decorations, {
  on_win = function(_, _, buffer)
    return by_buffer[buffer] ~= nil
  end,
  on_line = paint,
})

-- Tabs

local function release(tab)
  if tab.closed then
    return
  end
  tab.closed = true
  if tab.id and not tab.gone and client.is_running() then
    client.send('querent/release', { result = tab.id }, {}, function() end)
  end
  by_buffer[tab.buffer] = nil
  if vim.api.nvim_buf_is_valid(tab.buffer) then
    vim.api.nvim_buf_delete(tab.buffer, { force = true })
  end
end

--- For a tab whose buffer the user has deleted.
local function forget(tab)
  if tab.closed then
    return
  end
  local list = tab.session.tabs
  for index, other in ipairs(list) do
    if other == tab then
      table.remove(list, index)
      if tab.session.current == tab then
        tab.session.current = list[index] or list[index - 1]
      end
      break
    end
  end
  release(tab)
  bar.redraw()
end

local function index_of(tab)
  for index, other in ipairs(tab.session.tabs) do
    if other == tab then
      return index
    end
  end
end

--- Neovim's own signs for lines behind the last one look like the mark of a changed row.
local function fill_signs()
  local kept = vim.tbl_filter(function(part)
    return part ~= '' and not vim.startswith(part, 'eob:')
  end, vim.split(vim.go.fillchars, ',', { plain = true }))
  table.insert(kept, 'eob: ')
  return table.concat(kept, ',')
end

--- Shows a tab in the window, if there is one.
local function put(window, tab)
  local old = by_buffer[vim.api.nvim_win_get_buf(window)]
  if old and old ~= tab then
    old.top = vim.fn.line('w0', window)
    if window == vim.api.nvim_get_current_win() then
      M.end_selection(old)
    end
  end
  tab.session.current = tab
  shown_last[window] = tab.buffer
  vim.api.nvim_win_set_buf(window, tab.buffer)
  local rows = tab.kind == 'rows'
  local wraps = not rows and not (tab.plan and tab.database == 'oracle')
  util.plain_window(window, {
    winbar = '%{%v:lua.require\'querent.bar\'.results()%}',
    wrap = wraps,
    linebreak = wraps,
    breakindent = wraps,
    breakindentopt = tab.kind == 'plan' and 'shift:11' or '',
    cursorline = rows,
    -- The first two lines cover those that are scrolled to the top.
    scrolloff = rows and math.max(TOP, vim.go.scrolloff) or 0,
    sidescrolloff = 0,
    winfixheight = true,
    fillchars = fill_signs(),
    statuscolumn = rows and '%{%v:lua.require\'querent.results\'.sign()%}' or '',
  })
  if rows and height(tab) > 0 and vim.api.nvim_win_get_cursor(window)[1] <= TOP then
    vim.api.nvim_win_set_cursor(window, { TOP + 1, 1 })
  end
  show_info(tab)
  visible(tab)
  local row = vim.api.nvim_win_get_cursor(window)[1] - TOP
  local kept = tab.at[window] or tab.at.last
  if rows and kept and row >= 1 and row <= height(tab) then
    -- The columns can have got wider while the tab wasn't on the screen.
    set_cursor(window, tab, row, kept.column, kept.letters)
    arrange(window, tab)
  end
  if old ~= tab and tab.top then
    -- Neovim keeps only the cursor, and would put its line into the middle.
    vim.api.nvim_win_call(window, function()
      vim.fn.winrestview({ topline = tab.top })
    end)
  end
end

--- Opens the window below the one with the SQL, if it isn't there yet, and shows a tab.
local function show(tab, buffer)
  local window = M.window()
  if not window then
    local above = buffer and vim.fn.bufwinid(buffer) or -1
    if above == -1 or util.is_float(above) then
      above = util.main_window()
    end
    local height = math.max(7, math.floor(vim.o.lines * 0.4))
    height = math.min(height, math.max(3, vim.api.nvim_win_get_height(above) - 4))
    window = vim.api.nvim_open_win(tab.buffer, false, { split = 'below', win = above, height = height })
    vim.w[window].querent = 'results'
  end
  put(window, tab)
end

--- Makes room for a new tab: a tab without rows goes with the next run, and of the others the
--- oldest ones that nobody has kept. The one from which somebody comes stays.
local function make_room(session, from)
  local gone = {}
  local others = 0
  for index = #session.tabs, 1, -1 do
    local tab = session.tabs[index]
    if not tab.kept and tab.unsaved == 0 and not tab.editing and not (from and tab.number == from.number) then
      local stays = tab.kind == 'rows' or tab.kind == 'plan'
      others = others + (stays and 1 or 0)
      if not stays or others >= MOST_TABS then
        table.insert(gone, table.remove(session.tabs, index))
      end
    end
  end
  return gone
end

--- The tab with the last run of a statement, whose place the next one takes.
function M.last_of(session, sql)
  for _, tab in ipairs(session.tabs) do
    if tab.sql == sql and tab.connection == session.connection and not tab.kept then
      return tab
    end
  end
end

--- `instead` is the tab whose place this one takes, whatever its statement is.
--- What changes rows, and what is about rows at all, by the names in `keys.lua`.
local CHANGES = { 'edit', 'save', 'replace', 'append', 'append_end', 'replace_rows', 'paste', 'null', 'new_row', 'copy_to_new', 'delete_row', 'delete_rows', 'undo', 'redo', 'revert', 'again', ':e!' }
local ROWS = { 'record', 'next_cell', 'previous_cell', 'select_down', 'select_up', 'copy_cell', 'copy_row', '/' }

--- Shows the keys that are of use in a tab. A plan can't be changed, and not everything has rows.
local function show_keys(tab)
  if tab.kind == 'rows' and not tab.plan then
    keys.help('results')
    return
  end
  local without, texts = vim.list_extend({ 'follow', 'more', 'sort', 'filter', 'all_rows' }, CHANGES), nil
  if tab.kind ~= 'rows' then
    vim.list_extend(without, ROWS)
    table.insert(without, tab.kind ~= 'plan' and 'copy' or nil)
    table.insert(without, tab.kind ~= 'error' and 'open' or nil)
    texts = {
      open = 'Go to the place of the error in the SQL',
      copy = 'Copy the plan, or the lines that are selected',
      copy_selection = 'In a selection: copy the marked text',
    }
  end
  keys.help('results', without, texts)
end

local function add(tab, buffer, instead)
  local session = tab.session
  numbers = numbers + 1
  tab.number = numbers
  tab.buffer = util.scratch('querent://result/' .. numbers, 'querent-results')
  by_buffer[tab.buffer] = tab
  if tab.kind == 'rows' then
    -- So that `:w` means something.
    vim.bo[tab.buffer].buftype = 'acwrite'
    vim.api.nvim_create_autocmd('BufWriteCmd', {
      buffer = tab.buffer,
      callback = function(event)
        edit.write(tab, event.match)
      end,
    })
  end
  local text
  vim.api.nvim_create_autocmd({ 'BufUnload', 'BufWipeout' }, {
    buffer = tab.buffer,
    callback = function()
      if tab.closed then
        return
      end
      text = vim.api.nvim_buf_get_lines(tab.buffer, 0, -1, false)
      vim.schedule(function()
        -- After `:edit` it is there again.
        if not (vim.api.nvim_buf_is_valid(tab.buffer) and vim.api.nvim_buf_is_loaded(tab.buffer)) then
          forget(tab)
        end
      end)
    end,
  })
  vim.api.nvim_create_autocmd('BufReadCmd', {
    buffer = tab.buffer,
    callback = function()
      if tab.kind ~= 'rows' then
        util.set_lines(tab.buffer, 0, -1, text or {})
      elseif not tab.closed then
        M.draw_again(tab)
        if tab.unsaved > 0 then
          async.go(edit.take_all_back, tab)
        end
      end
    end,
  })
  -- The same statement again takes the place of the last time.
  local place, busy
  local gone = {}
  for index, other in ipairs(session.tabs) do
    -- With other values it is the same too, but then nobody was asked about changes in there.
    local has_changes = other.unsaved > 0 or other.editing
    local is_alike = other.written ~= nil and other.written == tab.written and not has_changes
    local is_same = not instead
      and (other.sql == tab.sql or is_alike)
      and other.connection == tab.connection
      and not other.kept
    -- `run.lua` has asked about changes. Whatever came after that isn't lost here either. An error
    -- takes the place of nothing that somebody has typed.
    local may_go = M.may_go(other) and (other.unsaved == 0 or tab.kind == 'rows')
    if is_same or other == instead then
      if other.editing or not may_go and tab.kind == 'rows' then
        -- Somebody is typing a value in there, or has changed something since they were asked.
        busy = index
      elseif may_go then
        place = place or index
        tab.kept = tab.kept or other.kept
        arranging.hand_over(other, tab, not instead)
        other.successor = tab
        table.insert(gone, other)
      end
    end
  end
  if place then
    tab.from = follow.way_back(session.tabs, tab, gone)
    session.tabs[place] = tab
    session.tabs = vim.tbl_filter(function(other)
      return not vim.list_contains(gone, other)
    end, session.tabs)
  else
    gone = make_room(session, tab.from)
    table.insert(session.tabs, busy and math.min(busy, #session.tabs) + 1 or #session.tabs + 1, tab)
  end
  local origin = tab.from and vim.iter(ipairs(session.tabs)):find(function(_, other)
    return other.number == tab.from.number
  end)
  if origin then
    -- Next to where it comes from, which moves when this one was before it.
    local own = index_of(tab)
    table.remove(session.tabs, own)
    table.insert(session.tabs, own < origin and origin or origin + 1, tab)
  end
  local editing = M.editing_in(session)
  local changing = busy and session.tabs[busy] or nil
  if editing then
    if busy then
      editing.newer = tab
    end
  elseif not changing then
    session.current = tab
  end
  --- For keys that work on the row under the cursor, or on those that are selected.
  local function both(work)
    return {
      n = function()
        work()
      end,
      x = function()
        work(M.selected_rows())
      end,
    }
  end
  --- For keys that are about the value under the cursor, also when rows are selected.
  local function single(work)
    return {
      n = work,
      x = function()
        util.leave_selection()
        work()
      end,
    }
  end
  --- Selects rows as other programs do, beginning with the one under the cursor.
  local function select_row(key)
    return {
      n = function()
        vim.cmd.normal({ 'V' .. key, bang = true })
      end,
      x = function()
        vim.cmd.normal({ key, bang = true })
      end,
    }
  end
  --- What keys do, for those that exist.
  local function says(list)
    local parts = {}
    for _, its in ipairs(list) do
      local key = keys.first('results', its[1])
      if key then
        table.insert(parts, key .. ' ' .. its[2])
      end
    end
    return table.concat(parts, ', ')
  end
  local function pick_cell(by)
    return function()
      M.move_cell(by)
    end
  end
  tab.actions = {
    open = M.open_value,
    record = single(record.open),
    copy = {
      n = function()
        M.copy()
      end,
      x = function()
        local from, to = vim.fn.line('v'), vim.fn.line('.')
        util.leave_selection()
        M.copy(nil, math.min(from, to), math.max(from, to))
      end,
    },
    copy_selection = { x = M.copy_selection },
    copy_cell = M.copy_cell,
    copy_row = M.copy_row,
    next_cell = pick_cell(1),
    previous_cell = pick_cell(-1),
    sort = arranging.sort_here,
    filter = arranging.filter_here,
    all_rows = arranging.all_rows,
    next = function()
      M.step(vim.v.count1)
    end,
    previous = function()
      M.step(-vim.v.count1)
    end,
    tabs = function()
      M.pick(vim.v.count)
    end,
    keep = M.keep,
    edit = function()
      edit.change({})
    end,
    append = function()
      edit.change({ is_behind = true })
    end,
    append_end = function()
      edit.change({ at = 'end' })
    end,
    replace = function()
      edit.change({ is_empty = true })
    end,
    replace_rows = {
      x = function()
        edit.change({ is_empty = true, rows = M.selected_rows() })
      end,
    },
    save = function()
      async.go(edit.save, tab)
    end,
    select_down = select_row('j'),
    select_up = select_row('k'),
    paste = both(edit.paste),
    null = both(edit.null),
    revert = both(edit.revert),
    again = both(edit.again),
    new_row = edit.add,
    copy_to_new = edit.copy,
    follow = single(follow.follow),
    back = follow.back,
    delete_row = function()
      edit.delete(nil, nil, vim.v.count1)
    end,
    delete_rows = {
      x = function()
        local rows = M.selected_rows()
        edit.delete(rows[1], rows[2])
      end,
    },
    undo = edit.undo,
    redo = edit.redo,
    close = M.close,
    more = M.more,
    messages = M.messages,
    history = show_history,
    cancel = function()
      arranging.cancel(tab)
    end,
    hide = M.hide,
    help = function()
      show_keys(tab)
    end,
  }
  tab.explains = {
    y = function()
      return says({ { 'copy_cell', 'copies the value' }, { 'copy_row', 'the row' }, { 'copy_to_new', 'adds a row like this one' } })
    end,
    d = function()
      return says({ { 'delete_row', 'deletes the row' } })
    end,
    g = function()
      return says({ { 'follow', 'follows a foreign key' }, { 'null', 'sets null' }, { 'tabs', 'lists the tabs' }, { 'keep', 'keeps this one' }, { 'close', 'closes it' }, { 'history', 'shows what has run' }, { 'help', 'shows all keys' } })
    end,
  }
  -- The number in front of `G` and `gg` is that of a row, and the row may still be on its way. Where
  -- there are no rows, as in an error, it is that of a line.
  local function go(key, otherwise)
    return function()
      if tab.kind == 'rows' then
        M.go_to_row(tab, vim.v.count > 0 and vim.v.count or otherwise())
      else
        util.normal((vim.v.count > 0 and vim.v.count or '') .. key)
      end
    end
  end
  keys.map(tab.buffer, 'results', tab.actions, false, tab.explains, {
    gg = go('gg', function()
      return 1
    end),
  })
  -- In Vim, `c` waits for what to change, and whoever types on means the new value. It would lose the
  -- letters that belong to `c`, so it changes nothing.
  keys.explain_c(tab.buffer)
  vim.keymap.set('n', 'G', go('G', function()
    return height(tab)
  end), { buffer = tab.buffer, desc = 'Go to a row' })
  -- Keys that change text in a file, and `x`, after which somebody could believe that they have
  -- deleted a letter.
  local taken = vim.tbl_map(function(mapping)
    return mapping.lhs
  end, vim.api.nvim_buf_get_keymap(tab.buffer, 'n'))
  for letter in ('IODSrRxXJ'):gmatch('.') do
    if not vim.list_contains(taken, letter) then
      vim.keymap.set('n', letter, function()
        util.say(M.advice(tab))
      end, { buffer = tab.buffer, nowait = true, desc = 'What to press instead' })
    end
  end
  vim.keymap.set({ 'n', 'x' }, '<RightMouse>', '<LeftMouse>', { buffer = tab.buffer, desc = 'Go there' })
  map_clicks(tab)
  return function()
    local here = vim.api.nvim_get_current_buf()
    if editing and editing.editing then
      -- Nothing goes away under somebody's hands.
      if not busy or tab.kind == 'error' then
        util.say(('%s: %s'):format(session.label, vim.trim(info(tab):gsub('    .*$', ''))))
      end
    elseif changing then
      M.say_next_tab()
    elseif buffer and here ~= buffer and (vim.b[here].querent or vim.fn.bufwinid(buffer) == -1) then
      -- The user has gone on to another file, whose results are on the screen.
      util.say(('%s: %s'):format(session.label, vim.trim(info(tab):gsub('    .*$', ''))))
    else
      show(tab, buffer)
    end
    -- Only now, because closing a buffer that is on the screen would close its window. Others that show
    -- the same result go along.
    for _, old in ipairs(gone) do
      for _, window in ipairs(vim.fn.win_findbuf(old.buffer)) do
        if not util.is_float(window) then
          local shown = session.current
          put(window, vim.list_contains(session.tabs, tab) and tab or shown)
          session.current = shown
        end
      end
      release(old)
    end
    bar.redraw()
  end
end

--- Whether nothing gets lost with the rows of a tab. The user may have given up their changes, but only
--- those that were there when they said so.
function M.may_go(tab)
  return tab.unsaved == 0 or tab.may_go == tab.turn
end

function M.say_next_tab()
  local key = keys.first('results', 'next')
  -- Later, because Neovim empties the line for messages when it leaves the insert mode.
  vim.defer_fn(function()
    util.say('the statement has run again. Its rows are in the next tab' .. (key and (' (%s)'):format(key) or ''))
  end, 50)
end

--- The result of a session in which somebody types a value at this moment.
function M.editing_in(session)
  for _, tab in ipairs(session.tabs) do
    if tab.editing then
      return tab
    end
  end
end

--- What the keys do while a value is being changed, or nothing when that is over. `editing` has the
--- `column`, the number of `rows` that get it, and the `ways`.
function M.set_editing(tab, editing)
  tab.editing = editing
  show_info(tab)
  for _, window in ipairs(editing and {} or vim.fn.win_findbuf(tab.buffer)) do
    arrange(window, tab)
  end
end

--- Somebody has finished with a value, and its result had run again meanwhile. The new rows take the
--- place of the old ones, unless these have changes. Has to be called with `async.go`.
function M.finish_editing(tab)
  local newer = tab.newer
  tab.newer = nil
  if not newer or newer.closed or tab.closed then
    return
  elseif tab.unsaved > 0 or tab.kept then
    M.say_next_tab()
    return
  elseif newer.kind ~= 'rows' then
    return
  end
  local places = find_places(tab, { id = newer.id, count = newer.count, rows = newer.chunks[1] })
  local index = index_of(tab)
  if not index or tab.closed or newer.closed then
    return
  elseif tab.unsaved > 0 or tab.kept or tab.editing then
    -- Somebody has begun another change meanwhile.
    tab.newer = tab.editing and newer or nil
    if not tab.editing then
      M.say_next_tab()
    end
    return
  end
  table.remove(tab.session.tabs, index)
  if tab.session.current == tab then
    tab.session.current = newer
  end
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
    put(window, newer)
    if places[window] then
      put_back(window, newer, places[window])
    end
  end
  release(tab)
  bar.redraw()
end

--- What to press in a table for what other keys do in a file.
function M.advice(tab)
  local parts = {}
  for _, part in ipairs(
    tab.kind == 'rows'
        and {
          { 'edit', 'changes a value' },
          { 'delete_row', 'deletes a row' },
          { 'new_row', 'adds one' },
          { 'close', 'closes this tab' },
        }
      or { { 'close', 'closes this tab' }, { 'help', 'shows all keys' } }
  ) do
    local key = keys.first('results', part[1])
    if key then
      table.insert(parts, key .. ' ' .. part[2])
    end
  end
  return 'here ' .. table.concat(parts, ', ')
end

--- What all tabs have. Which table and column each value is from is in `tab.origin`, once
--- `edit.prepare` has asked for it. Whatever changes, sorts or follows values begins with that, with
--- `sql`, and with the `connection` and its `version`.
---
--- - `database`: the kind of it
--- - `plan`: the rows or the text are how the database runs the statement in `planned`, see `plan.lua`
--- - `unsaved`: how many rows have changes. These are in `edits`, see `edit.lua`
--- - `turn`: grows with each change of them
--- - `undo`, `redo`: earlier and later states of `edits`
--- - `at`: by window, the row, the column and the letter where the cursor belongs, and the `last` of them
--- - `layouts`: the widths of the columns after each change, by the number that `layout` had then
--- - `problems`: by row, why it couldn't be saved, as `lines`
--- - `overwrites`: by row and column, what somebody else has written there since
--- - `vanished`: by row, whether somebody else has deleted it
--- - `editing`: a value that is being changed at this moment, see `set_editing`
--- - `newer`: rows of the same statement that came meanwhile
--- - `may_go`: the user has given up the changes for the rows that are on their way
--- - `arranged`: the `filter` and the `order` of its rows, if somebody wants them, see `arrange.lua`
--- - `is_awaited`: the database is just being asked for rows with these, which take its place
--- - `asked`: what somebody has typed for its rows, also see there
--- - `is_recounted`: rows were added or deleted since these were read, so `count` may not be all
local function new_tab(order, statement, options)
  local session = sessions.home(order.session)
  return {
    session = session,
    connection = order.connection,
    version = order.version,
    production = order.rules.production,
    database = order.rules.kind,
    unsaved = 0,
    turn = 0,
    undo = {},
    redo = {},
    at = {},
    problems = {},
    overwrites = {},
    vanished = {},
    title = title_with(statement, options.instead),
    sql = statement.text,
    plan = statement.plan,
    planned = statement.plan and statement.explains.text,
    -- As it was written, with parameters. The rows for other values take its place.
    written = statement.source or options.instead and options.instead.written,
    from = options.from or options.instead and options.instead.from,
    class = statement.class,
    -- It could hold a password, so nothing about its rows is written down either.
    secret = statement.secret or options.instead and options.instead.secret,
    of = options.of,
    lines = 0,
  }
end

local OPEN = ' The transaction is open. `:Querent commit` keeps the changes, `:Querent rollback` undoes them.'
--- When a part of it may be kept or undone already, neither is true for everything.
local OPEN_MIXED = ' The transaction is open. `:Querent commit` or `:Querent rollback` ends it.'

--- Adds and shows the answer to a statement of an order.
---
--- - `of`: the number of the statement in a file and how many there are
--- - `buffer`: the SQL that it comes from
--- - `many`: it has as many rows as there is room for
--- - `row`, and maybe `column`: where the cursor goes
--- - `instead`: a tab whose place this one takes
--- - `arranged`: the filter and the order of these rows
--- - `from`: the tab from which the user has come, see `follow.lua`
--- - `totals`: of all statements of a file, instead of this one
function M.add(order, statement, answer, options)
  if answer.columns and #answer.columns == 0 then
    -- PostgreSQL has rows without any column: `select from orders`. There is nothing to see of them.
    client.send('querent/release', { result = answer.result }, {}, function() end)
    answer.columns = nil
  end
  local totals = options.totals
  local session = sessions.home(order.session)
  local tab = vim.tbl_extend('error', new_tab(order, statement, options), {
    notices = answer.notices,
    elapsed = totals and totals.elapsed or answer.elapsedMs,
    affected = totals and totals.affected or answer.affected,
    renewed = answer.renewed,
    -- Somebody who has cancelled can still get the others.
    many = options.many and not options.cancelled,
    table = answer.table,
    was_cancelled = options.cancelled,
    kind = answer.plan and answer.plan.text and 'plan' or answer.columns and 'rows' or 'text',
    arranged = arranging.state(options.arranged),
  })
  -- A list of keys in Redis. Enter goes on to the value of one.
  tab.is_keys = order.rules.kind == 'redis'
    and answer.columns ~= nil
    and #answer.columns == 2
    and answer.columns[1].name == 'key'
    and answer.columns[2].name == 'type'
  -- Its rows ended with its session, if the file has another connection by now.
  tab.gone = order.session.closed
  local old = tab.kind == 'rows' and options.instead or nil
  if tab.kind == 'rows' and not old then
    old = M.last_of(session, statement.text)
  end
  local places
  if old and not old.closed and old.kind == 'rows' then
    local is_arranged, is_sorted = arranging.is_other(old, options.arranged)
    places = find_places(old, {
      id = answer.result,
      count = answer.rowCount,
      rows = answer.rows,
      is_arranged = is_arranged,
      is_sorted = is_sorted,
    })
  end
  local display = add(tab, options.buffer, options.instead)
  local is_replaced = old and old ~= tab and not vim.list_contains(session.tabs, old)
  if tab.kind ~= 'rows' then
    local lines = { '', '' }
    if session.transaction == 'open' and (not tab.plan or tab.class ~= 'read') then
      tab.advice = #lines
      tab.is_mixed = session.mixed
      table.insert(lines, session.mixed and OPEN_MIXED or OPEN)
      table.insert(lines, '')
    end
    local first = #lines
    if tab.kind == 'plan' then
      tab.id, tab.truncated = answer.result, answer.truncated
      vim.list_extend(lines, plan.lines(tab, answer.plan))
    end
    vim.list_extend(lines, notice_lines(tab.notices))
    lines[1] = info(tab)
    util.set_lines(tab.buffer, 0, -1, lines)
    if tab.kind == 'plan' then
      plan.paint(tab, first)
    end
    display()
    return tab
  end
  tab.id, tab.truncated = answer.result, answer.truncated
  local room = (M.window() and vim.api.nvim_win_get_width(M.window()) or vim.o.columns) - 1
  for _, column in ipairs(answer.columns) do
    util.without_null(column)
  end
  tab.columns, tab.room = answer.columns, room
  if options.instead then
    -- They are the same columns, and each stays where it is.
    tab.widths = options.instead.grid and options.instead.grid.widths
  end
  fill(tab, answer)
  display()
  for window, place in pairs(is_replaced and places or {}) do
    if vim.api.nvim_win_is_valid(window) and vim.api.nvim_win_get_buf(window) == tab.buffer then
      put_back(window, tab, place)
      stick(window)
    end
  end
  read_on(tab)
  edit.prepare(tab)
  return tab
end

--- Takes rows of an answer in place of those that are there.
function fill(tab, answer)
  tab.count = answer.rowCount
  tab.grid = grid.new(tab.columns, tab.room, (tab.arranged or {}).order, tab.widths)
  tab.layout, tab.chunks, tab.drawn, tab.loading, tab.marks, tab.signs = 0, {}, {}, {}, {}, {}
  tab.drawn_edits, tab.drawn_new = nil, nil
  if #answer.rows == math.min(CHUNK, tab.count) then
    tab.chunks[1] = answer.rows
    grid.fit(tab.grid, answer.rows)
  end
  tab.layouts = { [0] = vim.deepcopy(tab.grid.widths) }
  local first = {}
  tab.lines = math.min(tab.count, LINES)
  for index = 1, tab.lines do
    first[index] = ''
  end
  if tab.count == 0 then
    first = { ' No rows.' }
  end
  set_lines(tab, 0, -1, vim.list_extend({ info(tab), grid.header(tab.grid) }, first))
  if tab.count > 0 then
    draw(tab, 1)
  end
end

--- Writes all lines again, after Neovim has emptied the buffer.
function M.draw_again(tab)
  local before = {}
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
    before[window] = tab.at[window] or tab.at.last
  end
  local lines = { info(tab), grid.header(tab.grid) }
  for row = 1, tab.lines do
    lines[TOP + row] = ''
  end
  if tab.count == 0 then
    lines[TOP + 1] = ' No rows.'
  end
  tab.drawn, tab.drawn_new = {}, nil
  set_lines(tab, 0, -1, lines)
  M.draw_changes(tab)
  for window, kept in pairs(before) do
    if height(tab) > 0 then
      set_cursor(window, tab, math.max(1, math.min(kept.row, height(tab))), kept.column, kept.letters)
      arrange(window, tab)
    end
    stick(window)
  end
  visible(tab)
end

--- Adds the lines that are missing, and reads the rows that belong into them.
function read_on(tab)
  local id = tab.id
  async.go(function()
    -- A million lines take a moment, also without text.
    while tab.lines < tab.count and not tab.closed and tab.id == id do
      async.sleep(1)
      if tab.id == id and vim.api.nvim_buf_is_valid(tab.buffer) then
        local more = {}
        for index = 1, math.min(LINES, tab.count - tab.lines) do
          more[index] = ''
        end
        set_lines(tab, -1, -1, more)
        tab.lines = tab.lines + #more
        show_info(tab)
        local wanted = tab.wanted
        if wanted and wanted.row <= tab.lines and vim.api.nvim_win_is_valid(wanted.window) then
          M.go_to_row(tab, wanted.row, wanted.window)
        end
      end
    end
    if not tab.closed and tab.count > 0 then
      complete(tab)
    end
  end)
end

--- Shows the same rows as they are now, after `querent/save`. Changes that weren't saved stay.
--- `is_saved`: the changes are in these rows, and `forget` makes them no changes any more. Has to be
--- called with `async.go`.
function M.refill(tab, answer, is_saved, forget)
  local places = find_places(tab, { id = answer.result, count = answer.rowCount, rows = answer.rows, is_saved = is_saved })
  if tab.closed or not vim.api.nvim_buf_is_valid(tab.buffer) then
    return
  end
  if forget then
    forget()
  end
  end_selection(tab)
  tab.renewed_from = { id = tab.id, is_saved = is_saved }
  arranging.adjust(tab, answer.rowCount - tab.count)
  tab.id, tab.is_outdated = answer.result, nil
  fill(tab, answer)
  M.draw_changes(tab)
  for window, place in pairs(places) do
    if vim.api.nvim_win_is_valid(window) and vim.api.nvim_win_get_buf(window) == tab.buffer then
      -- A new row stands at the end, also if nobody knows its key.
      if not place.found and place.at.is_new and is_saved and not answer.incomplete then
        place.found = tab.count - #place.new + place.at.from_end
      elseif not place.found and place.at.is_new and not is_saved then
        place.found = tab.count + place.at.from_end
      end
      put_back(window, tab, place)
      stick(window)
    end
  end
  read_on(tab)
end

--- Runs the statement of a tab once more, in its place. Nobody has asked for that, so it asks nothing
--- either: where somebody has changed something meanwhile, the rows stay as they are.
function M.run_again(tab)
  arranging.again(tab, { is_automatic = true })
end

--- Adds and shows an error, in words and with its place in the statement. `advice` is Querent's own.
function M.add_error(order, statement, err, options)
  local data = type(err.data) == 'table' and util.without_null(vim.deepcopy(err.data)) or {}
  local tab = vim.tbl_extend('error', new_tab(order, statement, options), {
    notices = data.notices or {},
    kind = 'error',
    cancelled = data.kind == 'cancelled',
    is_unknown = err.is_unknown,
    renewed = err.renewed,
    source = options.buffer,
    where = err.where,
  })
  -- What has failed has measured nothing.
  tab.title = tab.title:gsub('^measured: ', 'plan: ')
  local session = tab.session
  local display = add(tab, options.buffer)
  local lines = { info(tab), '' }
  vim.list_extend(lines, util.quoted(err.message))
  tab.error_lines = tab.cancelled and 0 or #lines - 1
  for _, part in ipairs({ { 'Detail', data.detail }, { 'Hint', data.hint }, { 'Code', data.code } }) do
    if part[2] then
      vim.list_extend(lines, util.quoted(('%s: %s'):format(part[1], part[2])))
    end
  end
  if data.position and not tab.cancelled then
    -- The line of the statement with an arrow below.
    local before = vim.fn.strcharpart(statement.text, 0, data.position)
    local _, breaks = before:gsub('\n', '')
    local line = vim.split(statement.text, '\r?\n')[breaks + 1]
    local column = util.width((before:match('[^\n]*$'):gsub('\t', ' ')))
    table.insert(lines, '')
    table.insert(lines, '   ' .. line:gsub('\t', ' '))
    table.insert(lines, '   ' .. (' '):rep(column) .. '^')
    local key = keys.first('results', 'open')
    if err.line and key then
      table.insert(lines, '')
      table.insert(lines, (' %s goes to line %d'):format(key, err.line + 1))
    end
  end
  if options.advice then
    table.insert(lines, '')
    table.insert(lines, ' ' .. options.advice)
  end
  if session.transaction == 'failed' then
    table.insert(lines, '')
    tab.advice = #lines
    table.insert(
      lines,
      ' The transaction has failed. The database accepts nothing more until `:Querent rollback`, which undoes it.'
    )
  end
  if #tab.notices > 0 then
    table.insert(lines, '')
    vim.list_extend(lines, notice_lines(tab.notices))
  end
  util.set_lines(tab.buffer, 0, -1, lines)
  display()
  return tab
end

--- Shows the last tab of a session again. Says so if there is none.
function M.open(session, buffer)
  local tab = session.current or session.tabs[#session.tabs]
  if tab then
    show(tab, buffer)
  else
    util.say('nothing has run here yet')
  end
end

local nothing

--- Puts back what belongs into the window, after a file has got into it.
function M.restore(window)
  for _, session in ipairs(sessions.all) do
    if session.current and session.current.buffer == shown_last[window] then
      put(window, session.current)
      return
    end
  end
  vim.api.nvim_win_close(window, false)
end

--- Follows the user to another buffer with SQL, if the window is open. Rows of another file, maybe
--- of another database, would look as if they belonged to this one.
function M.follow(session)
  local window = M.window()
  if not window then
    return
  end
  local tab = session and session.current
  if tab then
    if vim.api.nvim_win_get_buf(window) ~= tab.buffer then
      put(window, tab)
    end
    return
  end
  -- `:bdelete` leaves a buffer without the keys.
  if not nothing or not vim.api.nvim_buf_is_loaded(nothing) then
    nothing = util.scratch('querent://result/nothing', 'querent-results')
    keys.map(nothing, 'results', {
      -- Neovim would look for a manual.
      record = function()
        util.say('nothing has run in this file yet, so there is no row here')
      end,
      hide = M.hide,
      history = show_history,
      help = function()
        keys.help('results')
      end,
    })
  end
  util.set_lines(nothing, 0, -1, { ' Nothing has run in this file yet.' })
  vim.api.nvim_win_set_buf(window, nothing)
  util.plain_window(window, {
    winbar = '%{%v:lua.require\'querent.bar\'.results()%}',
    cursorline = false,
    winfixheight = true,
  })
  stick(window)
end

function M.hide()
  local window = M.window()
  if window and #vim.api.nvim_tabpage_list_wins(0) > 1 then
    vim.api.nvim_win_close(window, false)
    util.swallow_q()
  end
end

--- The tab on the screen, with its window.
local function current()
  local window = M.window()
  local tab = window and by_buffer[vim.api.nvim_win_get_buf(window)]
  if not tab then
    util.say('there are no results on the screen. `:Querent results` shows them')
  end
  return tab, window
end

function M.step(by)
  local tab, window = current()
  if tab then
    local list = tab.session.tabs
    put(window, list[(index_of(tab) - 1 + by) % #list + 1])
  end
end

local function by_number(number)
  for _, tab in pairs(by_buffer) do
    if tab.number == number then
      return tab
    end
  end
end

function M.show_number(number)
  local tab, window = by_number(number), M.window()
  if tab and window then
    put(window, tab)
  end
end

local function close(tab)
  local list = tab.session.tabs
  local index = index_of(tab)
  table.remove(list, index)
  local next_one = list[index] or list[index - 1]
  if tab.session.current == tab then
    tab.session.current = next_one
  end
  for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
    if next_one then
      put(window, next_one)
    elseif #vim.api.nvim_tabpage_list_wins(0) > 1 then
      vim.api.nvim_win_close(window, false)
    end
  end
  release(tab)
  bar.redraw()
end

--- Closes a tab, after a question if it has changes that aren't saved.
local function close_safely(tab)
  local function go()
    -- Nobody waits for the rows any more that were to take its place. In PostgreSQL, a cancel can end an
    -- open transaction, and that isn't worth it.
    if tab.is_awaited and tab.session.transaction == 'idle' then
      sessions.cancel(tab.session)
    end
    close(tab)
  end
  if tab.unsaved == 0 then
    go()
    return
  end
  async.go(function()
    if edit.settle(tab, 'Close this result') and not tab.closed then
      go()
    end
  end)
end

function M.close_number(number)
  local tab = by_number(number)
  if tab then
    close_safely(tab)
  end
end

function M.close()
  local tab = current()
  if tab and tab.kept then
    util.say(
      ('you keep this result. %s lets it go, and then it can be closed'):format(
        keys.first('results', 'keep') or '`:Querent keep`'
      )
    )
  elseif tab then
    close_safely(tab)
  end
end

--- Shows a tab before a question about it.
function M.bring(tab)
  local window = M.window()
  if window then
    put(window, tab)
  else
    show(tab)
  end
end

--- Remembers what is in front, before a question brings other rows there. Returns a function that
--- puts it back, for a user who stays.
function M.remember()
  local window = M.window()
  local tab = window and by_buffer[vim.api.nvim_win_get_buf(window)]
  local before = vim.tbl_map(function(session)
    return { session = session, current = session.current }
  end, sessions.all)
  return function()
    for _, its in ipairs(before) do
      if its.current and vim.list_contains(its.session.tabs, its.current) then
        its.session.current = its.current
      end
    end
    local now = M.window()
    if now and tab and not tab.closed then
      put(now, tab)
    elseif now and not window and #vim.api.nvim_tabpage_list_wins(0) > 1 then
      vim.api.nvim_win_close(now, false)
    end
  end
end

--- Goes to a tab by its place, or lets the user pick one.
function M.pick(place)
  local tab, window = current()
  if not tab then
    return
  end
  local list = tab.session.tabs
  if place > 0 then
    if list[place] then
      put(window, list[place])
    end
    return
  end
  local items = {}
  for index, other in ipairs(list) do
    table.insert(items, {
      text = other.sql,
      tab = other,
      parts = {
        { ('%2d '):format(index), 'QuerentDim' },
        { other.kept and '• ' or '  ' },
        { util.shorten(util.one_line(other.planned or other.sql), 60) },
        { arranging.mark(other), 'QuerentKey' },
        { '  ' .. (other.kind == 'error' and (other.is_unknown and 'unknown' or other.cancelled and 'cancelled' or 'failed') or other.plan and 'plan' or other.kind == 'rows' and util.many(other.count, 'row') or 'done'), 'QuerentDim' },
      },
    })
  end
  picker.pick({ title = 'Results', items = items, selected = index_of(tab) }, function(item)
    if item and not item.tab.closed and vim.api.nvim_win_is_valid(window) then
      put(window, item.tab)
    end
  end)
end

function M.keep()
  local tab = current()
  if not tab then
    return
  end
  local kept = 0
  for _, other in ipairs(tab.session.tabs) do
    kept = kept + (other.kept and 1 or 0)
  end
  if not tab.kept and kept >= MOST_KEPT then
    util.warn(('you keep %d results already, which is the most. Let one go first'):format(kept))
    return
  end
  tab.kept = not tab.kept
  bar.redraw()
end

-- Cells

--- The row and column under the cursor. Nothing above the first row.
local function cell_under_cursor()
  local tab, window = current()
  if not tab or tab.kind ~= 'rows' or height(tab) == 0 then
    return
  end
  local place = place_in(window, tab)
  return tab, place.row, place.column, place, window
end

--- Where the cursor is, for `edit.lua`: the `tab`, its `window`, the `row` and `column`, and where the
--- value is in the line. With `anywhere` also without rows, and then without a `row`.
function M.place(anywhere)
  local tab, row, column, its, window = cell_under_cursor()
  if not tab or row < 1 or row > height(tab) then
    tab, window = current()
    if not tab then
      return
    elseif tab.kind ~= 'rows' then
      util.say('there are no rows here')
      return
    end
    return anywhere and { tab = tab, window = window } or nil
  end
  return record.place({
    tab = tab,
    window = window,
    row = row,
    column = column,
    byte = its.byte,
    layout = tab.layout,
    width = tab.grid.widths[column],
    -- How many letters of the value are before the cursor.
    letters = its.letters,
  })
end

--- The first and the last row of a selection, which ends with this. Nothing without one.
function M.selected_rows()
  if not vim.api.nvim_get_mode().mode:find('^[vV\22]') then
    return nil
  end
  local from, to = vim.fn.line('v'), vim.fn.line('.')
  util.leave_selection()
  return { math.min(from, to) - TOP, math.max(from, to) - TOP }
end

--- What the database has in a cell: a text, `vim.NIL`, or a table if it isn't all here. Nothing for a
--- new row, and for one that isn't here yet.
function M.cell_of(tab, row, column)
  local cells = row <= tab.count and row_at(tab, row)
  if not cells then
    return nil
  end
  return cells[column] == nil and vim.NIL or cells[column]
end

--- Where the cursor is, in words, for the bar.
---
--- With `is_short` only which row it is, if that can't be seen in the table.
function M.position(window, tab, is_short)
  if tab.kind ~= 'rows' or height(tab) == 0 then
    return ''
  end
  local row = math.max(1, vim.api.nvim_win_get_cursor(window)[1] - TOP)
  local column = tab.grid.columns[place_in(window, tab).column]
  local which = 'row ' .. util.count(row)
  local key = tab.origin and tab.origin.key or {}
  local left = vim.fn.winsaveview().leftcol
  local is_away = vim.iter(key):any(function(at)
    return grid.start_of(tab.grid, at + 1) <= left
  end)
  if row > tab.count then
    which = 'new row'
  elseif is_away and row_at(tab, row) then
    -- What tells which row this is has scrolled away.
    local parts = {}
    for _, at in ipairs(key) do
      local text = grid.cell(row_at(tab, row)[at + 1], 24)
      table.insert(parts, tab.grid.columns[at + 1].name .. ' ' .. text)
    end
    which = table.concat(parts, ', ')
  end
  if is_short then
    return is_away and which .. ' ' or ''
  end
  return ('%s · %s %s '):format(which, column.name, column.type)
end

function M.move_cell(by)
  local tab, row, column, _, window = cell_under_cursor()
  if not tab then
    return
  end
  local wanted = column + by
  if wanted < 1 then
    row, wanted = row - 1, #tab.grid.widths
  elseif wanted > #tab.grid.widths then
    row, wanted = row + 1, 1
  end
  if row >= 1 and row <= height(tab) then
    M.go_to_cell(tab, row, wanted, window)
  end
end

--- Puts the cursor on a value. Without a column it stays in that where it is.
function M.go_to_cell(tab, row, column, window)
  window = window or own_window(tab)
  if not window or row < 1 or row > vim.api.nvim_buf_line_count(tab.buffer) - TOP then
    return
  end
  if column then
    set_cursor(window, tab, row, column, 0)
    -- All of the value, if it fits, and not only its first letter.
    seen[window] = nil
    arrange(window, tab)
  else
    local place = place_in(window, tab)
    set_cursor(window, tab, row, place.column, place.letters)
  end
end

--- The whole value of a cell and whether its end is missing. Has to be called with `async.go`.
local function whole(tab, row, column)
  local given = edit.value(tab, row, column)
  if given ~= nil then
    return given
  end
  local cells = row_at(tab, row)
  if not cells then
    return nil, 'this row isn\'t here yet'
  end
  local value = cells[column]
  if type(value) == 'table' and not tab.gone then
    local answer, err =
      client.request('querent/cell', { result = tab.id, row = row - 1, column = column - 1 })
    if not answer then
      return nil, err.message
    end
    value = answer.value == nil and vim.NIL or answer.value
  end
  if type(value) == 'table' then
    return value.cut, nil, value.length
  end
  return value
end

M.whole = whole

function M.open_value()
  local tab, window = current()
  if not tab then
    return
  end
  if tab.kind == 'error' then
    M.go_to_error(tab)
    return
  end
  local row, column
  tab, row, column = cell_under_cursor()
  if not tab or row < 1 then
    return
  end
  local at = bound_rows.bind(tab, row)
  async.go(function()
    if tab.is_keys then
      M.open_key(tab, row)
      return
    end
    local value, problem, length = whole(tab, row, column)
    if value == nil then
      util.warn(problem)
      return
    end
    local its = tab.grid.columns[column]
    require('querent.value').show(value, {
      title = ('%s  %s'):format(its.name, its.type),
      kind = its.kind,
      length = length,
      edit = edit.can_change(tab, row, column) and not length and function(options)
        -- The row that was shown, whatever is under the cursor by now.
        local now = bound_rows.now(at)
        if now and by_buffer[tab.buffer] == tab then
          M.go_to_cell(tab, now, column)
          edit.change(options)
        else
          edit.say_changed()
        end
      end or nil,
      save = function()
        async.go(edit.save, tab)
      end,
    })
  end)
end

--- Reads the value of a key with the command for its type. Has to be called with `async.go`.
function M.open_key(tab, row)
  local key, problem = whole(tab, row, 1)
  local kind = key and whole(tab, row, 2)
  if not key or type(kind) ~= 'string' then
    util.warn(problem or 'nobody knows what kind of value this key has')
    return
  elseif tab.connection ~= tab.session.connection then
    util.warn(
      ('these keys are from %s, but the file has the connection %s now'):format(
        tab.connection,
        tab.session.connection
      )
    )
    return
  end
  local answer, err = client.request('querent/readKey', { key = key, type = kind })
  if not answer then
    util.warn(err.message)
    return
  end
  require('querent.run').run(tab.session, { text = answer.text }, { version = tab.version, from = follow.from(tab) })
end

function M.go_to_error(tab)
  local window = tab.source and vim.api.nvim_buf_is_valid(tab.source) and vim.fn.bufwinid(tab.source) or -1
  if window == -1 or not tab.where then
    return
  end
  local line, column = tab.where()
  if not line then
    util.say('the statement has changed since it ran, so the place of this error isn\'t certain')
    return
  end
  vim.api.nvim_set_current_win(window)
  vim.api.nvim_win_set_cursor(window, { line + 1, column })
end

-- Copying

--- What somebody has copied last: the `text`, the `type` of its register, and its `kind`. From here that
--- is `value`, `null`, `row` or `other`, from a file `yank`, and from another program `elsewhere`. What
--- they have deleted isn't copied, although Neovim puts it into the same register.
local copied
--- What was deleted last, which some setups also put into the clipboard.
local deleted

--- Whether something can have been copied in another program since.
local was_away = false
--- What the clipboard had when somebody looked last.
local clipboard = ''

--- Puts a text where pasting finds it, in Neovim and in other programs.
local function take(text, what, kind)
  local register = vim.v.register
  copied = { text = text, type = 'v', kind = kind or 'other' }
  clipboard, was_away = text, false
  if register ~= '"' and register ~= '+' and register ~= '*' then
    vim.fn.setreg(register, text)
  else
    vim.fn.setreg('"', text)
    if vim.fn.has('clipboard') == 1 then
      vim.fn.setreg('+', text)
    end
  end
  util.say(what .. ' copied')
end

local function read_clipboard()
  if vim.fn.has('clipboard') == 0 then
    return ''
  end
  local ok, text = pcall(vim.fn.getreg, '+')
  return ok and text or ''
end

--- What pasting into a value means: a text or `vim.NIL`, or nothing and why not. Without another
--- register, it is what was copied last, here or elsewhere.
function M.pasted()
  local register = vim.v.register
  local text, kind = '', 'v'
  -- With `clipboard=unnamedplus`, this is the register without a name.
  local is_named = register ~= '"' and not (register == '+' and vim.o.clipboard:find('unnamedplus', 1, true))
    and not (register == '*' and vim.o.clipboard:find('unnamed', 1, true))
  if is_named then
    text, kind = vim.fn.getreg(register), vim.fn.getregtype(register)
  else
    -- Register 0 has what was yanked before the plugin was there.
    copied = copied or { text = vim.fn.getreg('0'), type = vim.fn.getregtype('0'), kind = 'before' }
    if was_away or copied.kind ~= 'yank' then
      local outside = read_clipboard()
      if outside ~= '' and outside ~= clipboard and outside ~= copied.text and outside ~= deleted then
        copied = { text = outside, type = vim.fn.getregtype('+'), kind = 'elsewhere' }
      end
      clipboard, was_away = outside, false
    end
    text, kind = copied.text, copied.type
  end
  if copied and text == copied.text then
    if copied.kind == 'null' then
      return vim.NIL
    elseif copied.kind == 'value' then
      -- As it is in the database, with whatever it ends.
      return text, nil, true
    elseif copied.kind == 'row' then
      local new, value = keys.first('results', 'copy_to_new'), keys.first('results', 'copy_cell')
      return nil,
        ('a whole row was copied.%s%s'):format(
          new and (' %s makes a new row like this one'):format(new) or '',
          value and (', %s copies one value'):format(value) or ''
        )
    end
  end
  if text == '' then
    local value = keys.first('results', 'copy_cell')
    return nil, 'nothing was copied' .. (value and ('. %s copies a value'):format(value) or '')
  end
  return util.without_last_break(text)
end

function M.copy_cell()
  local tab, row, column = cell_under_cursor()
  if not tab or row < 1 then
    return
  end
  async.go(function()
    local value, problem, length = whole(tab, row, column)
    if value == nil then
      util.warn(problem)
    elseif value == vim.NIL then
      take('', 'null', 'null')
    else
      take(value, length and ('the first %s characters'):format(util.count(#value)) or 'the value', not length and 'value' or nil)
    end
  end)
end

local FORMATS = { csv = 'CSV', json = 'JSON', insert = 'insert statements' }

--- `offset` counts from 0.
local function export(tab, format, offset, limit, without_header, id)
  if id and id ~= tab.id then
    util.warn('the rows have been read again meanwhile, so nothing was copied. Try once more')
    return
  end
  if tab.gone then
    util.warn('the session of this result has ended. Run the statement again to copy its rows')
    return
  end
  -- The engine has the rows as they are in the database.
  if offset >= tab.count and tab.count > 0 or tab.count == 0 then
    util.warn('this row isn\'t in the database yet. `:w` saves it, and then it can be copied')
    return
  end
  async.go(function()
    local answer, err = client.request('querent/export', {
      result = tab.id,
      format = format,
      offset = offset,
      limit = limit,
      withoutHeader = without_header,
    })
    if not answer then
      util.warn(err.message)
      return
    end
    local without = edit.touches(tab, offset + 1, offset + answer.rows) and ', without the changes that aren\'t saved,' or ''
    take(
      answer.text,
      ('%s as %s%s'):format(util.many(answer.rows, 'row'), FORMATS[format], without),
      without_header and answer.rows == 1 and 'row' or nil
    )
    if answer.cut > 0 then
      util.warn(
        ('%s longer than 1,000,000 characters and lost the end'):format(
          answer.cut == 1 and '1 value was' or util.count(answer.cut) .. ' values were'
        )
      )
    end
  end)
end

function M.copy_row()
  local tab, row = cell_under_cursor()
  if tab and row >= 1 then
    export(tab, 'csv', row - 1, 1, true)
  end
end

--- Copies rows. Without a format, asks what to copy. The lines are those of a selection.
function M.copy(format, first_line, last_line)
  local tab, row = cell_under_cursor()
  if not tab then
    tab = current()
    if tab and tab.kind == 'plan' and not format then
      local lines = first_line and vim.api.nvim_buf_get_lines(tab.buffer, first_line - 1, last_line, false)
      take(lines and table.concat(lines, '\n') or tab.tree.text, lines and 'the selected text' or 'the plan', 'value')
    end
    return
  end
  if format and not first_line then
    export(tab, format, 0, nil)
    return
  end
  local items, id = {}, tab.id
  local function offer(what, offset, limit)
    -- Rows of a join have no single table to go into.
    for _, name in ipairs(tab.table and { 'csv', 'json', 'insert' } or { 'csv', 'json' }) do
      table.insert(items, {
        text = what .. ' ' .. FORMATS[name],
        parts = { { what .. ' as ' }, { FORMATS[name], 'QuerentKey' } },
        run = function()
          export(tab, name, offset, limit, nil, id)
        end,
      })
    end
  end
  if first_line then
    local first, last = math.max(1, first_line - TOP), math.min(tab.count, last_line - TOP)
    if last < first then
      return
    end
    if format then
      export(tab, format, first - 1, last - first + 1)
      return
    end
    offer(first == last and 'This row' or ('These %s'):format(util.many(last - first + 1, 'row')), first - 1, last - first + 1)
  else
    offer(
      (tab.truncated and 'The first ' or 'All ') .. util.many(tab.count, 'row'),
      0,
      nil
    )
    offer('This row', math.max(row, 1) - 1, 1)
  end
  picker.pick({ title = 'Copy', items = items }, function(item)
    if item then
      item.run()
    end
  end)
end

--- Goes to a row in one window, now or when it has arrived.
function M.go_to_row(tab, row, window)
  window = window or own_window(tab)
  if not window then
    return
  end
  row = math.max(1, math.min(row, height(tab)))
  local lines = tab.lines < tab.count and tab.lines or height(tab)
  tab.wanted = row > lines and { row = row, window = window } or nil
  if lines > 0 then
    local place = place_in(window, tab)
    set_cursor(window, tab, math.max(1, math.min(row, lines)), place.column, place.letters)
  end
  visible(tab)
end

--- Scrolls until so many lines below the cursor are on the screen.
function M.make_room(tab, lines)
  local window = own_window(tab)
  if not window then
    return
  end
  vim.api.nvim_win_call(window, function()
    local below = vim.fn.winheight(0) - vim.fn.winline()
    if below < lines then
      util.normal((lines - below) .. '<C-e>')
    end
  end)
end

--- Copies the selected rows as CSV, or a part of a value that is selected within one column. In the
--- window of a row, it copies the text there.
function M.copy_selection()
  local buffer = vim.api.nvim_get_current_buf()
  local tab = by_buffer[buffer]
  local mode = vim.fn.mode()
  local from, to = vim.fn.getpos('v'), vim.fn.getpos('.')
  local text = vim.fn.getregion(from, to, { type = mode })
  util.leave_selection()
  if not tab and not record.tab_in(buffer) then
    return
  elseif not tab or tab.kind ~= 'rows' or (mode == 'v' and #text == 1 and not text[1]:find('│', 1, true)) then
    take(table.concat(text, '\n'), 'the selected text', 'value')
    return
  end
  local first = math.max(1, math.min(from[2], to[2]) - TOP)
  local last = math.min(tab.count, math.max(from[2], to[2]) - TOP)
  if first <= last then
    export(tab, 'csv', first - 1, last - first + 1, true)
  end
end

--- Which of the two lines at the top is under the mouse, the column of the screen in there, and the
--- window. Nothing if it is somewhere else. Over scrolled rows, the small window with a copy of these
--- lines counts.
local function top_under_mouse(tab)
  local mouse = vim.fn.getmousepos()
  if not vim.api.nvim_win_is_valid(mouse.winid) or vim.api.nvim_win_get_buf(mouse.winid) ~= tab.buffer then
    return nil
  end
  local place = vim.fn.getwininfo(mouse.winid)[1]
  local line = mouse.winrow - place.winbar
  if line < 1 or line > TOP or (place.topline > 1 and not sticky[mouse.winid]) then
    return nil
  end
  -- The first column is for the marks of the rows.
  return line, mouse.wincol - (tab.kind == 'rows' and 1 or 0), mouse.winid
end

--- The name of the key whose hint is at a column of the first line.
local function hint_at(tab, column)
  for _, hint in ipairs(tab.hints or {}) do
    if column > hint[1] and column <= hint[2] then
      return hint[3]
    end
  end
end

--- Whether a key means a column or all rows, and not the row under the cursor. Whoever has waited for
--- sorted rows presses these the moment that they come.
function needs_no_row(tab, typed)
  local names = { 'sort', 'filter', 'all_rows' }
  for _, name in ipairs(names) do
    for _, key in ipairs(keys.of('results', name)) do
      if vim.keycode(key) == typed then
        return true
      end
    end
  end
  if vim.endswith(typed, vim.keycode('<LeftMouse>')) or vim.endswith(typed, vim.keycode('<LeftRelease>')) then
    local line, column = top_under_mouse(tab)
    local hint = line == 1 and hint_at(tab, column)
    return line == TOP or line == 1 and (not hint or vim.list_contains(names, hint))
  end
  return false
end

--- Sorts by the column whose name is under the mouse.
local function click_name(tab, column, window)
  column = column + vim.fn.getwininfo(window)[1].leftcol
  local last = #tab.grid.widths
  if column < 1 or column > grid.start_of(tab.grid, last) + tab.grid.widths[last] then
    return
  end
  local wanted = grid.column_at(tab.grid, column)
  if height(tab) > 0 then
    M.go_to_cell(tab, math.max(1, place_in(window, tab).row), wanted, window)
  end
  arranging.sort(tab, wanted)
end

--- Does what the hint under the mouse says, or sorts by the column whose name is there. Returns
--- whether the mouse is over one of these lines.
function M.click(tab)
  local line, column, window = top_under_mouse(tab)
  if not line then
    return false
  elseif line == TOP then
    if tab.kind == 'rows' then
      click_name(tab, column, window)
    end
    return true
  end
  local actions = {
    open = M.open_value,
    record = record.open,
    follow = follow.follow,
    back = follow.back,
    next_cell = function()
      M.move_cell(1)
    end,
    copy = M.copy,
    edit = function()
      edit.change({})
    end,
    new_row = edit.add,
    sort = arranging.sort_here,
    filter = arranging.filter_here,
    all_rows = arranging.all_rows,
    undo = edit.undo,
    [':w'] = function()
      async.go(edit.save, tab)
    end,
    save = function()
      async.go(edit.save, tab)
    end,
    help = function()
      show_keys(tab)
    end,
  }
  local work = actions[hint_at(tab, column)]
  if work then
    work()
  end
  return true
end

--- Maps what the mouse does over the two lines at the top.
function map_clicks(tab)
  for _, count in ipairs({ '', '2-', '3-', '4-' }) do
    local press, release = ('<%sLeftMouse>'):format(count), ('<%sLeftRelease>'):format(count)
    -- The window of a value opens when the button is up. Otherwise Neovim would take the way from
    -- here to there for a selection.
    local usual = count == '2-' and '<LeftMouse>' or press
    vim.keymap.set('n', press, function()
      -- The cursor stays on the row that the hints mean.
      return top_under_mouse(tab) and '<Ignore>' or usual
    end, { buffer = tab.buffer, expr = true, desc = 'Go there' })
    local other = vim.api.nvim_buf_call(tab.buffer, function()
      return vim.fn.maparg(release, 'n', false, true)
    end)
    vim.keymap.set('n', release, function()
      -- The second click in a row is another one here, and not a double click.
      if not M.click(tab) and other.callback then
        other.callback()
      end
    end, { buffer = tab.buffer, desc = 'Do what is written there' })
  end
end

-- More

function M.more()
  local tab, window = current()
  if not tab then
    return
  end
  if tab.plan then
    util.say('a plan has no more rows')
  elseif tab.kind ~= 'rows' or not tab.truncated then
    util.say('these are all rows')
  elseif tab.class ~= 'read' then
    util.warn('this statement may change something, so it doesn\'t run again by itself')
  elseif tab.many then
    util.warn('there is no room for more. The engine keeps 64 MB of a result at most')
  elseif tab.connection ~= tab.session.connection then
    util.warn(
      ('these rows are from %s, but the file has the connection %s now'):format(
        tab.connection,
        tab.session.connection
      )
    )
  else
    arranging.more(tab)
  end
end

function M.messages()
  local tab = current()
  if not tab then
    return
  end
  if #tab.notices == 0 then
    util.say('the database has said nothing about this statement')
    return
  end
  float.show({ title = 'What the database has said', lines = notice_lines(tab.notices) })
end

-- What happens to the window

local group = vim.api.nvim_create_augroup('querent.results', {})

local function each_window(work)
  for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    -- The work can close one of the small windows, which are in this list too.
    if is_ours(window) then
      work(window, by_buffer[vim.api.nvim_win_get_buf(window)])
    end
  end
end

vim.api.nvim_create_autocmd({ 'WinScrolled', 'WinResized', 'BufWinEnter' }, {
  group = group,
  callback = function(event)
    each_window(function(window, tab)
      if tab and event.event == 'WinResized' then
        -- Fewer hints fit, or more.
        show_info(tab)
      end
      if tab then
        arrange(window, tab)
      end
      stick(window)
      if tab then
        visible(tab)
      end
    end)
    -- Neovim keeps the small windows when the one below them is closed.
    for window in pairs(sticky) do
      if not vim.api.nvim_win_is_valid(window) then
        close_sticky(window)
      end
    end
  end,
})

vim.api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(event)
    close_sticky(tonumber(event.match))
    seen[tonumber(event.match)] = nil
    for _, tab in pairs(by_buffer) do
      tab.at[tonumber(event.match)] = nil
    end
  end,
})

vim.api.nvim_create_autocmd('CursorMoved', {
  group = group,
  pattern = 'querent://result/*',
  callback = function(event)
    local tab = by_buffer[event.buf]
    if not tab or tab.kind ~= 'rows' then
      return
    end
    local cursor = vim.api.nvim_win_get_cursor(0)
    if vim.api.nvim_buf_line_count(event.buf) <= TOP then
      -- Neovim has just emptied it, and the rows come back.
      return
    end
    last_window = vim.api.nvim_get_current_win()
    if cursor[1] <= TOP and height(tab) > 0 and vim.fn.mode() == 'n' then
      vim.api.nvim_win_set_cursor(0, { TOP + 1, cursor[2] })
    end
    local here = vim.api.nvim_get_current_win()
    local place = place_in(here, tab)
    if place.row >= 1 and line_text(tab, place.row) ~= '' then
      tab.at[here] = { row = place.row, column = place.column, letters = place.letters }
      tab.at.last = tab.at[here]
      if target_here(tab) ~= tab.target then
        show_info(tab)
      end
    end
    arrange(here, tab, true)
    bar.redraw()
  end,
})

--- `:quit!` and `ZQ` would throw a result away. Here they only hide the window, as `:quit` does: a
--- buffer that another window shows stays.
vim.api.nvim_create_autocmd('QuitPre', {
  group = group,
  pattern = 'querent://result/*',
  callback = function(event)
    if not by_buffer[event.buf] then
      return
    end
    local other = vim.api.nvim_open_win(event.buf, false, {
      relative = 'editor',
      row = 0,
      col = 0,
      width = 1,
      height = 1,
      focusable = false,
      hide = true,
      noautocmd = true,
    })
    vim.schedule(function()
      if vim.api.nvim_win_is_valid(other) then
        vim.api.nvim_win_hide(other)
      end
    end)
  end,
})

--- Takes away all tabs of a session that ends, but for those with changes that aren't saved: the
--- session lives on with them, see `buffers.lua`.
function M.drop(session)
  local left = {}
  for index = #session.tabs, 1, -1 do
    local tab = session.tabs[index]
    for _, window in ipairs(vim.fn.win_findbuf(tab.buffer)) do
      if #vim.api.nvim_tabpage_list_wins(0) > 1 then
        vim.api.nvim_win_close(window, true)
      end
    end
    if tab.unsaved > 0 then
      table.insert(left, 1, tab)
    else
      release(tab)
    end
  end
  session.tabs, session.current = left, left[1]
end

local ENDED = {
  commit = ' The transaction has ended, and its changes are kept.',
  rollback = ' The transaction has ended, and its changes are undone.',
  committed = ' The transaction has been committed.',
  rolled_back = ' The transaction has been rolled back.',
  lost = ' The transaction was lost. The database has undone its changes.',
  unsure = ' The transaction was lost. Nobody knows whether its changes are kept, so look first.',
}

events.on('sessions', function()
  -- What to do about a transaction is of no use after its end. What became of it is.
  for _, tab in pairs(by_buffer) do
    local session = tab.session
    if tab.gone and tab.hints and not tab.is_shown_gone then
      -- The first line still names the keys that change and save.
      tab.is_shown_gone = true
      show_info(tab)
    end
    if tab.in_transaction and session.transaction == 'idle' then
      -- Changes of its rows were saved in there.
      tab.in_transaction = nil
      if session.ended == 'rollback' or session.ended == 'lost' then
        tab.is_outdated = 'what was saved is undone, run it again'
      elseif session.ended ~= 'commit' then
        tab.is_outdated = 'run it again to see what is kept'
      end
      show_info(tab)
    end
    if tab.advice and session.transaction == 'idle' then
      set_lines(tab, tab.advice, tab.advice + 1, {
        ENDED[session.ended] or ' The transaction has ended.',
      })
      tab.advice = nil
      tab.undone = session.ended == 'rollback' or session.ended == 'lost'
      show_info(tab)
    elseif tab.advice and session.transaction == 'open' and session.mixed and not tab.is_mixed then
      tab.is_mixed = true
      set_lines(tab, tab.advice, tab.advice + 1, { OPEN_MIXED })
    end
  end
end)

vim.api.nvim_create_autocmd({ 'WinEnter', 'WinLeave' }, {
  group = group,
  -- The hints depend on where the cursor is.
  callback = vim.schedule_wrap(function()
    each_window(function(_, tab)
      if tab and config.options.hints then
        show_info(tab)
      end
    end)
  end),
})

vim.api.nvim_create_autocmd('FocusGained', {
  group = group,
  callback = function()
    was_away = true
  end,
})

vim.api.nvim_create_autocmd('TextYankPost', {
  group = group,
  callback = function()
    local event = vim.v.event
    local text = table.concat(event.regcontents, '\n') .. (event.regtype == 'V' and '\n' or '')
    if event.operator ~= 'y' then
      deleted = text
    elseif event.regname == '' or event.regname == '+' or event.regname == '*' then
      copied, was_away = { text = text, type = event.regtype, kind = 'yank' }, false
    end
  end,
})

--- Pastes that came while a key was held back. They were made after it, so they come after it.
local held = {}

--- Puts in what was pasted while a key had to wait, once the key has had its effect.
function M.flush_pastes()
  if util.is_holding() then
    -- The key hasn't had its effect yet.
    return
  end
  local list = held
  held = {}
  for _, lines in ipairs(list) do
    if not cell.paste_first(lines) then
      vim.paste(lines, -1)
    end
  end
end

util.when_released = M.flush_pastes

--- A paste of the terminal, such as Cmd-V, goes into the value under the cursor.
local paste = vim.paste
local pasted = {}
--- Whether the paste that is just coming was meant for rows that have changed since. A long one comes
--- in parts.
local is_ignored = false
vim.paste = function(lines, phase)
  local tab = by_buffer[vim.api.nvim_get_current_buf()]
  local mode = vim.api.nvim_get_mode().mode
  local is_cell = cell.takes_paste()
  local is_held = util.is_holding() and tab ~= nil and tab.kind == 'rows'
  if not is_cell and (not tab or tab.kind ~= 'rows' or not (mode == 'n' or mode:find('^[vV\22]'))) then
    return paste(lines, phase)
  end
  if phase < 2 then
    pasted = {}
    is_ignored = false
  end
  is_ignored = is_ignored or not is_cell and not is_held and util.swallows_paste()
  if is_ignored then
    return true
  end
  -- The first line of a part goes on with the last one of the part before.
  if #pasted > 0 then
    pasted[#pasted] = pasted[#pasted] .. (lines[1] or '')
    vim.list_extend(pasted, lines, 2)
  else
    vim.list_extend(pasted, lines)
  end
  if phase == -1 or phase == 3 then
    local text = table.concat(pasted, '\n')
    pasted = {}
    if is_held then
      table.insert(held, vim.split(text, '\n', { plain = true }))
      return true
    end
    if is_cell then
      cell.paste(vim.split(text, '\n', { plain = true }))
      return true
    end
    text = util.without_last_break(text)
    -- The row is the one of this moment, whatever is typed before the text goes in.
    local place = edit.place_for(M.selected_rows())
    vim.schedule(function()
      edit.put(text, place)
    end)
  end
  return true
end

vim.api.nvim_create_autocmd('CmdlineEnter', {
  group = group,
  pattern = { '/', '?' },
  callback = function()
    local tab = by_buffer[vim.api.nvim_get_current_buf()]
    if tab and tab.kind == 'rows' and tab.count > SMALL and not tab.searched then
      tab.searched = true
      show_info(tab)
      vim.cmd.redraw()
    end
  end,
})

return M
