--- Small things that several parts need.
local M = {}

--- How the windows over others take their colors, see `colors.lua`.
M.FLOAT =
  'NormalFloat:QuerentFloat,FloatBorder:QuerentFloatBorder,FloatTitle:QuerentFloatTitle,FloatFooter:QuerentFloatTitle'

--- The last message: its number, and the window if it has one.
local message = { number = 0 }

local function close_message()
  if message.window then
    pcall(vim.api.nvim_win_close, message.window, true)
    vim.on_key(nil, message.keys)
    message.window = nil
  end
end

--- Shows a message that doesn't fit into the line at the bottom, or wouldn't stay there. Neovim would
--- stop at a long one and wait for Enter. It goes away with a key, once there was time to read it.
local function show_message(text, group)
  local width = math.min(76, vim.o.columns - 4)
  local lines = M.wrap(text, width - 2)
  local widest = 0
  for index, line in ipairs(lines) do
    lines[index] = ' ' .. line
    widest = math.max(widest, M.width(lines[index]) + 1)
  end
  local buffer = vim.api.nvim_create_buf(false, true)
  vim.bo[buffer].bufhidden = 'wipe'
  vim.api.nvim_buf_set_lines(buffer, 0, -1, false, lines)
  message.window = vim.api.nvim_open_win(buffer, false, {
    relative = 'editor',
    anchor = 'SE',
    row = vim.o.lines - vim.o.cmdheight - 1,
    col = vim.o.columns,
    width = widest,
    height = math.min(#lines, math.max(1, vim.o.lines - 6)),
    style = 'minimal',
    border = 'rounded',
    title = ' Querent ',
    focusable = false,
    noautocmd = true,
    zindex = 90,
  })
  vim.wo[message.window].winhighlight =
    ('NormalFloat:QuerentFloat,FloatBorder:%s,FloatTitle:%s'):format(group, group)
  local shown = vim.uv.hrtime()
  message.keys = vim.api.nvim_create_namespace('')
  vim.on_key(function(_, typed)
    if typed ~= '' and vim.uv.hrtime() - shown > 3000000000 then
      vim.schedule(close_message)
    end
  end, message.keys)
end

--- Neovim's own way to show messages. A plugin of the user may have another one, which has room.
local function is_plain()
  local source = debug.getinfo(vim.notify, 'S').source
  -- Compiled into Neovim, or from its runtime folder.
  return source:find('^@?vim/_') ~= nil or source:find('/lua/vim/_', 1, true) ~= nil
end

local function tell(text, level)
  close_message()
  message.number = message.number + 1
  local full = 'Querent: ' .. text
  -- While somebody types, `-- INSERT --` takes the place of the message at once.
  local is_covered = vim.o.showmode and vim.startswith(vim.api.nvim_get_mode().mode, 'i')
  -- The last columns of the line are for the keys of an unfinished command and for the ruler.
  if is_plain() and (is_covered or full:find('\n', 1, true) or M.width(full) > vim.o.columns - 30) then
    show_message(text, level == vim.log.levels.WARN and 'QuerentWarning' or 'QuerentDim')
  else
    vim.notify(full, level)
  end
  return message.number
end

--- Both return a number for `M.clear_message`.
function M.say(text)
  return tell(text, vim.log.levels.INFO)
end

function M.warn(text)
  return tell(text, vim.log.levels.WARN)
end

--- Takes the last message away, because something new begins and it would soon be wrong. With a
--- number, only if it is that one.
function M.clear_message(number)
  if message.number == 0 or (number and number ~= message.number) then
    return
  end
  message.number = message.number + 1
  if message.window then
    close_message()
  else
    vim.api.nvim_echo({ { '' } }, false, {})
  end
end

--- A message as a sentence of its own.
function M.sentence(text)
  return text:sub(1, 1):upper() .. text:sub(2) .. '.'
end

--- `5,000`
function M.count(number)
  local text = ('%d'):format(number):reverse():gsub('(%d%d%d)', '%1,'):reverse()
  return (text:gsub('^,', ''))
end

--- `1 row`, `5,000 rows`
function M.many(number, word)
  return ('%s %s%s'):format(M.count(number), word, number == 1 and '' or 's')
end

function M.duration(milliseconds)
  if milliseconds < 1000 then
    return ('%d ms'):format(milliseconds)
  elseif milliseconds < 60000 then
    return ('%.1f s'):format(milliseconds / 1000)
  end
  local seconds = math.floor(milliseconds / 1000)
  return ('%d min %d s'):format(math.floor(seconds / 60), seconds % 60)
end

--- JSON null arrives as `vim.NIL`, which counts as true in Lua.
function M.without_null(object)
  for key, value in pairs(object) do
    if value == vim.NIL then
      object[key] = nil
    end
  end
  return object
end

function M.width(text)
  if text:find('[^\32-\126]') then
    return vim.api.nvim_strwidth(text)
  end
  return #text
end

--- The beginning of a text, with dots if something is missing. `limit` counts screen columns.
function M.shorten(text, limit)
  if M.width(text) <= limit then
    return text
  end
  -- In a tiny window there can be no room at all, and nothing is shorter than an empty text.
  limit = math.max(1, limit)
  local short = vim.fn.strcharpart(text, 0, limit - 1)
  while M.width(short) > limit - 1 do
    short = vim.fn.strcharpart(short, 0, vim.fn.strchars(short) - 1)
  end
  return short .. '…'
end

--- One line, whatever the text has inside.
function M.one_line(text)
  return (text:gsub('%s*[\r\n]%s*', ' '):gsub('\t', ' '))
end

--- Breaks a text into lines of a limited width, between words where possible.
function M.wrap(text, width)
  -- Each line has to take something away from the text.
  width = math.max(1, width)
  local lines = {}
  for _, line in ipairs(vim.split(text, '\n')) do
    local rest = line
    while M.width(rest) > width do
      local part = vim.fn.strcharpart(rest, 0, width)
      local space = part:match('^.*()%s')
      if space and space > 1 then
        part = rest:sub(1, space - 1)
      end
      table.insert(lines, part)
      rest = vim.trim(rest:sub(#part + 1))
    end
    table.insert(lines, rest)
  end
  return lines
end

--- A buffer for a window of Querent's own.
function M.scratch(name, filetype)
  -- One that `:mksession` has brought back has the name, and nothing else.
  local old = name and vim.fn.bufnr('^' .. vim.fn.escape(name, '[]*?{},\\') .. '$') or -1
  if old ~= -1 then
    vim.api.nvim_buf_delete(old, { force = true })
  end
  local buffer = vim.api.nvim_create_buf(false, true)
  if name then
    vim.api.nvim_buf_set_name(buffer, name)
  end
  vim.bo[buffer].bufhidden = 'hide'
  vim.bo[buffer].undolevels = -1
  vim.bo[buffer].filetype = filetype
  vim.bo[buffer].modifiable = false
  return buffer
end

function M.set_lines(buffer, first, last, lines)
  vim.bo[buffer].modifiable = true
  vim.api.nvim_buf_set_lines(buffer, first, last, false, lines)
  vim.bo[buffer].modifiable = false
end

--- Settings of a window that shows something else than a file.
function M.plain_window(window, more)
  local options = {
    number = false,
    relativenumber = false,
    signcolumn = 'no',
    foldcolumn = '0',
    foldenable = false,
    statuscolumn = '',
    colorcolumn = '',
    wrap = false,
    list = false,
    spell = false,
    cursorline = true,
    cursorcolumn = false,
    conceallevel = 0,
  }
  -- With one line for all windows it belongs to the user.
  if vim.o.laststatus ~= 3 and not M.is_float(window) then
    options.statusline = ' '
  end
  for name, value in pairs(vim.tbl_extend('force', options, more or {})) do
    vim.api.nvim_set_option_value(name, value, { win = window, scope = 'local' })
  end
end

--- What the window belongs to: `sidebar`, `results`, or nothing for one of the user's.
function M.role(window)
  return vim.w[window].querent
end

function M.is_float(window)
  return vim.api.nvim_win_get_config(window).relative ~= ''
end

--- A window of the user's in this tab page, for a file. Makes one if there is none.
function M.main_window()
  local function fits(window)
    return window ~= 0
      and vim.api.nvim_win_is_valid(window)
      and not M.role(window)
      and not M.is_float(window)
      and not vim.wo[window].winfixbuf
  end
  local current = vim.api.nvim_get_current_win()
  if fits(current) then
    return current
  end
  local before = vim.fn.win_getid(vim.fn.winnr('#'))
  if fits(before) then
    return before
  end
  for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    if fits(window) then
      return window
    end
  end
  local buffer = vim.api.nvim_create_buf(true, false)
  for _, window in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
    if M.role(window) == 'results' then
      return vim.api.nvim_open_win(buffer, false, { split = 'above', win = window })
    end
  end
  return vim.api.nvim_open_win(buffer, false, { split = 'right', win = -1 })
end

--- A path without links in its folder, so that one file always has one name. Neovim resolves the
--- names of buffers as well. The file itself may not exist yet.
function M.real(path)
  path = vim.fs.normalize(path)
  local folder, rest = vim.fs.dirname(path), vim.fs.basename(path)
  while true do
    local found = vim.uv.fs_realpath(folder)
    if found then
      return vim.fs.joinpath(vim.fs.normalize(found), rest)
    end
    local parent = vim.fs.dirname(folder)
    if parent == folder then
      return path
    end
    rest = vim.fs.joinpath(vim.fs.basename(folder), rest)
    folder = parent
  end
end

--- What a database says, with a margin, so that nobody takes a line of it for one of Querent's.
function M.quoted(text)
  local lines = vim.split(text, '\r?\n')
  for index, line in ipairs(lines) do
    lines[index] = ' │ ' .. line:gsub('\t', ' ')
  end
  return lines
end

--- Whether Querent itself runs keys at this moment. `swallow` lets these through.
local are_own = false

--- Runs keys of Querent's own at once, without any mapping.
function M.normal(keys)
  local before = are_own
  are_own = true
  local ok, reason = pcall(vim.cmd.normal, { vim.keycode(keys), bang = true })
  are_own = before
  if not ok then
    error(reason, 0)
  end
end

--- A key that nobody has. It ends the wait for the next one, see `stop_reading` in `keys.lua`.
M.WAKE = vim.keycode('<F37>')

--- Begins a command that Querent puts in front of the keys that are waiting. Nothing may ignore it: what
--- follows it would then count as keys.
M.OWN = vim.keycode('<Cmd>')

--- Leaves the selection at once. Not with `nvim_feedkeys` and its `x`: that also runs all the keys
--- that are waiting already, before whoever has called this has looked at the text.
function M.leave_selection()
  M.normal('<Esc>')
end

--- Lets the engine answer before the next key counts, so that what somebody types without waiting
--- lands where it belongs. Neovim keeps the keys meanwhile. Returns whether `is_done` came true, and if
--- not, whether somebody has pressed Ctrl-C.
function M.hold(is_done, milliseconds)
  if is_done() then
    return true
  end
  M.holds = (M.holds or 0) + 1
  local worked, why = vim.wait(milliseconds or 2000, is_done, 5)
  M.holds = M.holds - 1
  if M.holds == 0 and M.when_released then
    vim.schedule(M.when_released)
  end
  return worked == true, why == -2
end

--- Called some time after the last key was held back.
M.when_released = nil

--- Whether a key is held back at this moment.
function M.is_holding()
  return (M.holds or 0) > 0
end

--- A text without one line break at its end. Whoever copies whole lines gets that break too and
--- doesn't mean it. A line break alone is one.
function M.without_last_break(text)
  local short = text:gsub('\r?\n$', '')
  return short ~= '' and short or text
end

--- As long as somebody types on without a break, in nanoseconds.
M.PAUSE = 300000000

--- What the last call of `swallow` ignores: in which `window`, the time of the `last` key, how to
--- `explain` it, and whether the first key `is_clear`.
local ignored = nil

local function stop_ignoring(its)
  vim.on_key(nil, its.watching)
  if ignored == its then
    ignored = nil
  end
end

--- Whether something that comes now was typed on without a break.
local function goes_on(its)
  local now = vim.uv.hrtime()
  -- In another window, keys mean something else.
  if now - its.last > M.PAUSE or vim.api.nvim_get_current_win() ~= its.window then
    return false
  end
  its.last, its.is_clear = now, nil
  if its.explain then
    vim.schedule(its.explain)
    its.explain = nil
  end
  return true
end

--- Ignores what somebody types on, after a key that would have begun a text and couldn't. In a table
--- these letters are keys that do something else. `explain` says why, with the first of them.
--- `is_clear` gets the very first key as it was pressed. If it returns true, nothing is ignored.
function M.swallow(explain, is_clear)
  local its = {
    window = vim.api.nvim_get_current_win(),
    last = vim.uv.hrtime(),
    explain = explain,
    is_clear = is_clear,
    watching = vim.api.nvim_create_namespace(''),
  }
  ignored = its
  vim.on_key(function(key, typed)
    if are_own or key == M.WAKE or typed == '' and (key == '' or key == M.OWN) then
      return
    end
    local is_clear_now = typed == vim.keycode('<Esc>')
      or typed == vim.keycode('<C-c>')
      or its.is_clear ~= nil and its.is_clear(typed)
    if is_clear_now or not goes_on(its) then
      stop_ignoring(its)
      return
    end
    return ''
  end, its.watching)
end

--- Whether a paste of the terminal belongs to what is ignored. `vim.on_key` doesn't see it.
function M.swallows_paste()
  if ignored and not goes_on(ignored) then
    stop_ignoring(ignored)
  end
  return ignored ~= nil
end

local MONTHS = { 'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec' }
local DAYS = { 'Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday' }

--- How many midnights lie between a time and now.
local function days_ago(time, now)
  local function noon(of)
    local date = os.date('*t', of)
    return os.time({ year = date.year, month = date.month, day = date.day, hour = 12 })
  end
  return math.floor((noon(now) - noon(time)) / 86400 + 0.5)
end

--- A time in few letters: `14:05`, `yesterday 14:05`, `28 Dec 14:05`, `28 Dec 2025`. If it has to be
--- `short`: `14:05`, `Thu 14:05`, `28 Dec`.
function M.when(time, now, short)
  now = now or os.time()
  local ago, date = days_ago(time, now), os.date('*t', time)
  local clock = ('%02d:%02d'):format(date.hour, date.min)
  local day = ('%d %s'):format(date.day, MONTHS[date.month])
  if ago == 0 then
    return clock
  elseif short then
    return ago > 0 and ago < 7 and DAYS[date.wday]:sub(1, 3) .. ' ' .. clock
      or ago > 180 and ('%s %d'):format(MONTHS[date.month], date.year)
      or day
  elseif ago == 1 then
    return 'yesterday ' .. clock
  elseif ago > 180 or ago < 0 then
    return ('%s %d'):format(day, date.year)
  end
  return day .. ' ' .. clock
end

--- The day of a time, for a sentence: `today`, `yesterday`, `Monday`, `28 Dec`.
function M.day(time, now)
  now = now or os.time()
  local ago, date = days_ago(time, now), os.date('*t', time)
  return ago == 0 and 'today'
    or ago == 1 and 'yesterday'
    or ago > 1 and ago < 7 and DAYS[date.wday]
    or ('%d %s'):format(date.day, MONTHS[date.month])
end

--- For a window that closes with `q`: another `q` right after it would begin to record a macro in
--- the file behind, and whatever is typed from then on ends up in a register.
function M.swallow_q()
  local buffer = vim.api.nvim_get_current_buf()
  if vim.fn.maparg('q', 'n') ~= '' then
    return
  end
  vim.keymap.set('n', 'q', '<Nop>', { buffer = buffer, nowait = true, desc = 'Querent: Nothing' })
  vim.defer_fn(function()
    pcall(vim.keymap.del, 'n', 'q', { buffer = buffer })
  end, 600)
end

return M
