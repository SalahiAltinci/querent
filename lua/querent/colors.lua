--- Colors, taken from the color scheme.
local M = {}

local LINKS = {
  QuerentBar = 'WinBar',
  QuerentBarDim = 'QuerentDim',
  QuerentConnection = 'QuerentTitle',
  QuerentBusy = 'DiagnosticInfo',
  QuerentDim = 'Comment',
  QuerentError = 'DiagnosticError',
  QuerentHeader = 'QuerentTitle',
  QuerentInfo = 'Normal',
  QuerentKey = 'Special',
  QuerentLine = 'QuerentDim',
  QuerentNull = 'QuerentDim',
  QuerentOutcome = 'DiagnosticHint',
  QuerentRunning = 'Visual',
  QuerentSelected = 'PmenuSel',
  QuerentWarning = 'DiagnosticWarn',
}

local function color(name, part)
  local group = vim.api.nvim_get_hl(0, { name = name, link = false })
  return group[part]
end

--- A color of the terminal, for one that can't show others.
local function terminal(name, part)
  local group = vim.api.nvim_get_hl(0, { name = name, link = false })
  return (group.cterm or {})[part] or group['cterm' .. part]
end

function M.set()
  for name, link in pairs(LINKS) do
    vim.api.nvim_set_hl(0, name, { link = link, default = true })
  end
  local function define(name, group)
    -- The bar of a window is bold in many schemes.
    group.nocombine = name:find('^QuerentTab') and true or nil
    group.default = true
    vim.api.nvim_set_hl(0, name, group)
  end
  local light = vim.o.background == 'light'
  local back = color('Normal', 'bg') or (light and 0xffffff or 0x000000)
  local front = color('Normal', 'fg') or (light and 0x000000 or 0xffffff)
  local red = color('DiagnosticError', 'fg') or (light and 0xb00000 or 0xff6060)
  local yellow = color('DiagnosticWarn', 'fg') or (light and 0x806000 or 0xffd060)
  local dim = color('Comment', 'fg')
  local term_red = terminal('DiagnosticError', 'fg') or 9
  define('QuerentTitle', { bold = true, fg = front })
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
  define('QuerentProductionName', { fg = red, bold = true, ctermfg = term_red, cterm = { bold = true } })
  define('QuerentBarProduction', { fg = red, ctermfg = term_red })
  define('QuerentTransaction', {
    fg = back,
    bg = yellow,
    ctermfg = light and 15 or 0,
    ctermbg = terminal('DiagnosticWarn', 'fg') or 11,
  })
  local selected = {
    bg = color('PmenuSel', 'bg') or color('Visual', 'bg') or color('TabLineSel', 'bg'),
    ctermbg = terminal('Visual', 'bg'),
  }
  local tab = { bg = color('TabLine', 'bg'), ctermbg = terminal('TabLine', 'bg') }
  if color('PmenuSel', 'reverse') or not selected.bg then
    selected = { bg = color('Visual', 'bg'), ctermbg = terminal('Visual', 'bg') }
  end
  if tab.bg == selected.bg then
    tab = {}
  end
  local function tabs(name, fore, bold)
    define(name, { fg = fore, bg = tab.bg, ctermbg = tab.ctermbg, bold = bold })
    define(name .. 'Current', { fg = fore, bg = selected.bg, ctermbg = selected.ctermbg, bold = bold })
  end
  tabs('QuerentTabDim', dim)
  tabs('QuerentTabProduction', red, true)
  tabs('QuerentTabError', red)
  define('QuerentTab', { fg = dim and front or nil, bg = tab.bg, ctermbg = tab.ctermbg })
  define('QuerentTabCurrent', { fg = front, bg = selected.bg, ctermbg = selected.ctermbg, bold = true, cterm = { bold = true } })
end

return M
