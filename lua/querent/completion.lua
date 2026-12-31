--- Completion while typing, for those who have no plugin for it.
local config = require('querent.config')
local util = require('querent.util')

local M = {}

local function has_plugin()
  for _, name in ipairs({ 'blink.cmp', 'cmp', 'mini.completion', 'coq' }) do
    if package.loaded[name] then
      return true
    end
  end
  return false
end

--- After how many milliseconds to ask again when there was no list. The first time in a database
--- the engine is still reading its tables, and somebody who types fast has stopped before that.
local AGAIN = { 250, 750, 2000, 5000 }

--- Whether a list is or was on the screen since the last one ended, and the line in which somebody
--- has closed one: they don't want it back.
local shown, closed = false, nil

local function here()
  return vim.api.nvim_get_current_buf() .. ':' .. vim.api.nvim_win_get_cursor(0)[1] .. ':' .. vim.api.nvim_get_current_line()
end

--- Asks for a list after a letter, after a dot, and after a word with a space, where most plugins
--- don't.
local function ask(time)
  if vim.fn.pumvisible() == 1 or vim.api.nvim_get_mode().mode:sub(1, 1) ~= 'i' then
    return
  end
  if closed == here() then
    return
  end
  closed = nil
  local buffer, tick = vim.api.nvim_get_current_buf(), vim.b.changedtick
  local column = vim.api.nvim_win_get_cursor(0)[2]
  local before = vim.api.nvim_get_current_line():sub(1, column)
  if before:find('[%w_."`]$') or before:find('[%w_,)]%s$') then
    -- The first one is chosen from the start, so that Enter takes it. Not where no word has begun,
    -- because there Enter usually means a new line. Behind `on` the first one is the condition of
    -- the join, which is what everybody wants.
    local is_begun = not before:find('%s$') or before:lower():find('%f[%w]on%s$')
    vim.bo[buffer].completeopt = 'menuone,popup,' .. (is_begun and 'noinsert' or 'noselect')
    vim.lsp.completion.get()
    if AGAIN[time] then
      vim.defer_fn(function()
        local is_same = vim.api.nvim_get_current_buf() == buffer
          and vim.b.changedtick == tick
          and vim.api.nvim_win_get_cursor(0)[2] == column
        if is_same and vim.fn.pumvisible() == 0 then
          ask(time + 1)
        end
      end, AGAIN[time])
    end
  end
end

--- The engine has to use the words of the protocol, which knows no tables.
local KINDS = {
  [3] = 'function',
  [5] = 'column',
  [6] = 'alias',
  [8] = 'view',
  [9] = 'schema',
  [14] = 'keyword',
  [18] = 'condition',
  [22] = 'table',
  [25] = 'type',
}

local function convert(item)
  local detail = util.one_line(item.detail or '')
  if detail == KINDS[item.kind] then
    detail = ''
  end
  local short = util.shorten(detail, 40)
  local result = { kind = KINDS[item.kind], menu = short, info = short ~= detail and item.detail or '' }
  -- Neovim opens the list at the cursor and cuts it at the edge of the screen. What it can't show
  -- there stands next to the list in full.
  local room = vim.o.columns - vim.fn.screencol() - #(result.kind or '') - 4
  if util.width(item.label) > room then
    result.menu = ''
    result.info = item.label
  end
  return result
end

local function is_free(buffer, key)
  local mapping = vim.api.nvim_buf_call(buffer, function()
    return vim.fn.maparg(key, 'i', false, true)
  end)
  return vim.tbl_isempty(mapping) or (mapping.desc or ''):find('vim.snippet') ~= nil
end

local function press(key)
  return vim.api.nvim_replace_termcodes(key, true, false, true)
end

local function map_keys(buffer)
  local function map(key, work, text)
    if is_free(buffer, key) then
      vim.keymap.set('i', key, work, {
        buffer = buffer,
        expr = true,
        replace_keycodes = false,
        desc = 'Querent: ' .. text,
      })
    end
  end
  local function jump(by, key)
    -- As Neovim's own mapping, which this one covers.
    if vim.snippet.active({ direction = by }) then
      return press(('<Cmd>lua vim.snippet.jump(%d)<CR>'):format(by))
    end
    return press(key)
  end
  --- Whether one is chosen in the list, and whether it is more than what is there already.
  local function chosen()
    if vim.fn.pumvisible() ~= 1 then
      return false, false
    end
    local list = vim.fn.complete_info({ 'selected', 'items' })
    local item = list.selected >= 0 and list.items[list.selected + 1]
    if not item then
      return false, false
    end
    local before = vim.api.nvim_get_current_line():sub(1, vim.api.nvim_win_get_cursor(0)[2])
    local word = item.word:lower()
    return true, #word > 0 and before:sub(-#word):lower() ~= word
  end
  map('<Tab>', function()
    if vim.fn.pumvisible() ~= 1 then
      return jump(1, '<Tab>')
    end
    return press(chosen() and '<C-y>' or '<C-n><C-y>')
  end, 'Take it from the list')
  map('<S-Tab>', function()
    return vim.fn.pumvisible() == 1 and press('<C-p>') or jump(-1, '<S-Tab>')
  end, 'Go to the one before in the list')
  map('<CR>', function()
    local _, is_new = chosen()
    if vim.fn.pumvisible() == 1 and not is_new then
      -- The word is complete, so this is the end of the line.
      return press('<C-e><CR>')
    end
    return press(is_new and '<C-y>' or '<CR>')
  end, 'Take it from the list')
end

local group = vim.api.nvim_create_augroup('querent.completion', {})

--- Sets up a buffer. A plugin can be loaded as late as with the first insert mode, so the
--- decision falls then.
function M.enable(buffer, client)
  local offered = client.server_capabilities.completionProvider
  if offered and not vim.list_contains(offered.triggerCharacters or {}, ' ') then
    -- The engine names only the dot, because a space is not worth asking for in every editor. A
    -- plugin that looks at this asks behind a join too.
    offered.triggerCharacters = { '.', ' ' }
  end
  vim.api.nvim_clear_autocmds({ group = group, buffer = buffer })
  if not config.options.completion then
    return
  end
  local ready = false
  vim.api.nvim_create_autocmd('InsertEnter', {
    group = group,
    buffer = buffer,
    callback = function()
      if ready or client:is_stopped() or has_plugin() then
        return
      end
      ready = true
      if vim.fn.exists('&autocomplete') == 1 then
        -- Neovim's own would ask for other things at the same time.
        vim.bo[buffer].autocomplete = false
      end
      vim.lsp.completion.enable(true, client.id, buffer, { convert = convert })
      map_keys(buffer)
      vim.api.nvim_create_autocmd('CompleteChanged', {
        group = group,
        buffer = buffer,
        callback = function()
          shown = true
        end,
      })
      vim.api.nvim_create_autocmd('CompleteDone', {
        group = group,
        buffer = buffer,
        callback = function()
          if shown and vim.v.event.reason == 'cancel' then
            closed = here()
          end
          shown = false
        end,
      })
      vim.api.nvim_create_autocmd('TextChangedI', {
        group = group,
        buffer = buffer,
        callback = function()
          ask(1)
        end,
      })
      -- Somebody may have typed before the engine was there.
      ask(1)
    end,
  })
  if vim.api.nvim_get_current_buf() == buffer and vim.fn.mode() == 'i' then
    vim.api.nvim_exec_autocmds('InsertEnter', { group = group, buffer = buffer })
  end
end

function M.disable(buffer)
  vim.api.nvim_clear_autocmds({ group = group, buffer = buffer })
end

return M
