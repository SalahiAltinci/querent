--- Colors, taken from the color scheme. Many schemes have colors that can't be read on some of the
--- backgrounds used here, so each pair is checked, and corrected if it has to be.
local M = {}

--- The least contrast for text, and for what is less important, as the Web Content Accessibility
--- Guidelines count it.
M.TEXT = 4.5
M.LESS = 3

local function channels(color)
  return bit.rshift(color, 16), bit.band(bit.rshift(color, 8), 255), bit.band(color, 255)
end

local function mix(one, other, part)
  local result = 0
  local first, second = { channels(one) }, { channels(other) }
  for index = 1, 3 do
    result = result * 256 + math.floor(first[index] + (second[index] - first[index]) * part + 0.5)
  end
  return result
end

local function luminance(color)
  local sum = 0
  for index, share in ipairs({ 0.2126, 0.7152, 0.0722 }) do
    local value = select(index, channels(color)) / 255
    sum = sum + share * (value <= 0.04045 and value / 12.92 or ((value + 0.055) / 1.055) ^ 2.4)
  end
  return sum
end

--- From 1 for the same color to 21 for black and white.
function M.contrast(one, other)
  local first, second = luminance(one), luminance(other)
  return (math.max(first, second) + 0.05) / (math.min(first, second) + 0.05)
end

--- The color, or one near it that can be read on all of these backgrounds.
local function readable(color, backs, least)
  local function worst(candidate)
    local result = 21
    for _, back in ipairs(backs) do
      result = math.min(result, M.contrast(candidate, back))
    end
    return result
  end
  if worst(color) >= least then
    return color
  end
  local goal = worst(0xffffff) > worst(0x000000) and 0xffffff or 0x000000
  for step = 1, 10 do
    local candidate = mix(color, goal, step / 10)
    if worst(candidate) >= least then
      return candidate
    end
  end
  return goal
end

--- The colors that a group shows, with the color scheme's ways to say it untangled.
local function group(name)
  local found = vim.api.nvim_get_hl(0, { name = name, link = false })
  local cterm = found.cterm or {}
  if found.reverse then
    found.fg, found.bg = found.bg, found.fg
  end
  if cterm.reverse then
    found.ctermfg, found.ctermbg = found.ctermbg, found.ctermfg
  end
  return found
end

--- What was set last, as Neovim says it.
local last = {}

--- Called at the start and after each change of the color scheme.
function M.set()
  local light = vim.o.background == 'light'
  local normal = group('Normal')
  local back = normal.bg or (light and 0xffffff or 0x000000)
  local front = readable(normal.fg or (light and 0x000000 or 0xffffff), { back }, M.TEXT)
  -- Some schemes have white windows over a black screen, on which no color can be read as well.
  local float = group('NormalFloat').bg or back
  if M.contrast(front, float) < M.TEXT + 1 then
    float = back
  end
  local bar = group('WinBar').bg or back
  local function define(name, its)
    -- The user, or their scheme, can have set it. What is still there from the last scheme goes.
    its.default = not last[name] or not vim.deep_equal(vim.api.nvim_get_hl(0, { name = name }), last[name])
    vim.api.nvim_set_hl(0, name, its)
    last[name] = vim.api.nvim_get_hl(0, { name = name })
  end
  --- A group with the color of another one, readable on the backgrounds where it is used.
  local function text(name, from, least, more, others)
    local its = group(from)
    define(
      name,
      vim.tbl_extend('force', {
        fg = readable(its.fg or front, vim.list_extend({ back, float }, others or {}), least),
        ctermfg = its.ctermfg,
      }, more or {})
    )
  end
  define('QuerentFloat', { fg = front, bg = float, ctermfg = normal.ctermfg, ctermbg = normal.ctermbg })
  text('QuerentTitle', 'Normal', M.TEXT, { bold = true, cterm = { bold = true } })
  text('QuerentInfo', 'Normal', M.TEXT)
  text('QuerentHeader', 'Normal', M.TEXT, { bold = true, cterm = { bold = true } })
  text('QuerentDim', 'Comment', M.LESS)
  -- A value like others, so it has to be read as well, also in the line of the cursor.
  text('QuerentNull', 'Comment', M.TEXT, nil, { group('CursorLine').bg })
  define('QuerentFloatBorder', {
    fg = readable(group('FloatBorder').fg or front, { float }, M.LESS),
    bg = float,
    ctermfg = group('FloatBorder').ctermfg,
  })
  define('QuerentFloatTitle', {
    fg = readable(group('FloatTitle').fg or front, { float }, M.TEXT),
    bg = float,
    bold = true,
    ctermfg = group('FloatTitle').ctermfg,
    cterm = { bold = true },
  })
  -- Rows with changes. Each also has a mark in front, for screens without colors.
  text('QuerentChanged', 'DiagnosticWarn', M.TEXT, { bold = true, cterm = { bold = true } })
  text('QuerentNew', 'DiagnosticOk', M.TEXT, { bold = true, cterm = { bold = true } })
  text('QuerentDeleted', 'DiagnosticError', M.LESS, { strikethrough = true, cterm = { strikethrough = true } })
  text('QuerentLine', 'Comment', 1.5)
  text('QuerentKey', 'Special', M.TEXT)
  text('QuerentKeyword', 'Statement', M.TEXT)
  text('QuerentError', 'DiagnosticError', M.TEXT)
  text('QuerentWarning', 'DiagnosticWarn', M.TEXT)
  text('QuerentOutcome', 'DiagnosticHint', M.TEXT)
  text('QuerentProductionName', 'DiagnosticError', M.TEXT, { bold = true, cterm = { bold = true } })
  define('QuerentRunning', { link = 'Visual' })

  -- The one color that doesn't come from the scheme: many have a pale one for errors, and nobody
  -- should overlook this.
  define('QuerentProduction', {
    fg = 0xffffff,
    bg = 0xc4162a,
    bold = true,
    ctermfg = 15,
    ctermbg = 1,
    cterm = { bold = true },
  })

  -- The bars of the windows. They are bold in many schemes.
  local function on_bar(name, from, least, more)
    local its = group(from)
    define(
      name,
      vim.tbl_extend('force', {
        fg = readable(its.fg or front, { bar }, least),
        bg = bar,
        ctermfg = its.ctermfg,
        nocombine = true,
      }, more or {})
    )
  end
  on_bar('QuerentBar', 'WinBar', M.TEXT)
  on_bar('QuerentBarDim', 'Comment', M.LESS)
  on_bar('QuerentBarProduction', 'DiagnosticError', M.TEXT)
  on_bar('QuerentConnection', 'Normal', M.TEXT, { bold = true, cterm = { bold = true } })
  on_bar('QuerentBusy', 'DiagnosticInfo', M.TEXT)
  local yellow = group('DiagnosticWarn')
  local signal = yellow.fg or 0xe0b000
  define('QuerentTransaction', {
    fg = readable(back, { signal }, M.TEXT),
    bg = signal,
    ctermfg = light and 15 or 0,
    ctermbg = yellow.ctermfg or 11,
    nocombine = true,
  })

  -- Tabs. The current one stands out by its background, so that has to differ from the others.
  local tab = group('TabLine').bg or mix(back, front, 0.08)
  if M.contrast(front, tab) < M.TEXT then
    tab = mix(back, front, 0.08)
  end
  --- Whether two backgrounds are so alike that one takes a tab for a warning.
  local function is_like(one, other)
    local first, second = { channels(one) }, { channels(other) }
    local sum = 0
    for index = 1, 3 do
      sum = sum + (first[index] - second[index]) ^ 2
    end
    return math.sqrt(sum) < 120
  end
  local chosen
  for _, name in ipairs({ 'PmenuSel', 'Visual', 'TabLineSel' }) do
    local its = group(name).bg
    if
      not chosen
      and its
      and M.contrast(front, its) >= M.TEXT
      and M.contrast(its, tab) >= 1.2
      and not is_like(its, signal)
      and not is_like(its, 0xc4162a)
    then
      chosen = its
    end
  end
  for _, part in ipairs({ 0.28, 0.36, 0.44, 0.52 }) do
    local candidate = mix(back, front, part)
    if not chosen and M.contrast(candidate, tab) >= 1.2 then
      chosen = candidate
    end
  end
  chosen = chosen or front
  local function on_tab(name, from, least, bold)
    local its = group(from)
    for suffix, behind in pairs({ [''] = tab, Current = chosen }) do
      define(name .. suffix, {
        fg = readable(its.fg or front, { behind }, least),
        bg = behind,
        bold = bold or (suffix ~= '' and name == 'QuerentTab') or nil,
        ctermfg = its.ctermfg,
        cterm = { bold = bold, reverse = suffix ~= '' or nil },
        nocombine = true,
      })
    end
  end
  on_tab('QuerentTab', 'Normal', M.TEXT)
  on_tab('QuerentTabDim', 'Comment', M.LESS)
  on_tab('QuerentTabProduction', 'DiagnosticError', M.TEXT, true)
  on_tab('QuerentTabError', 'DiagnosticError', M.TEXT)
  on_tab('QuerentTabOpen', 'DiagnosticWarn', M.TEXT, true)
  -- The small window in which a value is changed.
  define('QuerentEditing', { fg = readable(front, { chosen }, M.TEXT), bg = chosen, cterm = { reverse = true } })
  define('QuerentSelected', { bg = chosen, cterm = { reverse = true } })
end

return M
