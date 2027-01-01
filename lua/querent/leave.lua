--- Asks before Neovim ends with an open transaction, or with changes in a result that aren't saved.
local async = require('querent.async')
local sessions = require('querent.session')
local util = require('querent.util')

local M = {}

local function unsettled()
  return vim.tbl_filter(sessions.has_changes, sessions.all)
end

--- Shows the windows again that were closed for leaving, if Neovim has stayed.
local bring_back
--- The window in which the user wanted to leave. The question shows the rows that it is about.
local left_from
--- Whether a question about leaving is open, or about to be.
local asking = false

function M.is_asking()
  return asking
end

local function stay()
  asking = false
  if bring_back then
    bring_back()
  end
  if left_from and vim.api.nvim_win_is_valid(left_from) then
    vim.api.nvim_set_current_win(left_from)
  end
  left_from = nil
end

--- A file that isn't saved, which keeps Neovim from leaving whatever becomes of the rest.
local function unsaved_file()
  for _, buffer in ipairs(vim.api.nvim_list_bufs()) do
    local kind = vim.bo[buffer].buftype
    if
      vim.api.nvim_buf_is_loaded(buffer)
      and vim.bo[buffer].modified
      and (kind == '' or kind == 'acwrite')
      and not vim.api.nvim_buf_get_name(buffer):find('^querent://')
    then
      return buffer
    end
  end
end

local function ask()
  async.go(function()
    local buffers = require('querent.buffers')
    util.clear_message()
    local file = unsaved_file()
    if file then
      -- Before any question: the answers would throw something away, and Neovim would stay.
      stay()
      local name = vim.fn.fnamemodify(vim.api.nvim_buf_get_name(file), ':t')
      util.warn(('%s has changes that aren\'t saved. `:wqall` saves them and leaves, `:qall!` loses them'):format(name ~= '' and name or 'a file without a name'))
      return
    end
    local plans = {}
    for _, session in ipairs(unsettled()) do
      local plan = buffers.decide(session, 'Leave Neovim')
      if not plan then
        stay()
        return
      end
      table.insert(plans, plan)
    end
    for _, plan in ipairs(plans) do
      if not buffers.carry(plan) then
        stay()
        return
      end
    end
    if not buffers.discard_all(plans) then
      stay()
      return
    end
    -- Without `!`, so that Neovim still speaks up for files that aren't saved.
    local ok, problem = pcall(vim.cmd.qall)
    if not ok then
      stay()
      util.warn((tostring(problem):gsub('^.-Vim%(%a+%):', '')))
    end
  end)
end

--- Nothing can stop Neovim from leaving but a buffer with changes. So this makes one for a moment,
--- and asks the question once Neovim has given up. `:qall!` leaves at once, as always.
vim.api.nvim_create_autocmd('ExitPre', {
  group = vim.api.nvim_create_augroup('querent.leave', {}),
  callback = function()
    -- What somebody is typing is a change too.
    require('querent.cell').settle()
    if #unsettled() == 0 then
      return
    end
    asking = true
    local window, before = vim.api.nvim_get_current_win(), vim.api.nvim_get_current_buf()
    left_from = window
    -- Neovim puts the first buffer with changes into this window. With a result it would become a
    -- window for results, and the file would be without one. So there is only the buffer from here.
    local hidden = {}
    for _, session in ipairs(unsettled()) do
      for _, tab in ipairs(sessions.unsaved(session)) do
        if vim.bo[tab.buffer].modified then
          vim.bo[tab.buffer].modified = false
          table.insert(hidden, tab.buffer)
        end
      end
    end
    -- With this option Neovim would ask a question of its own about the buffer, whose answer can
    -- lose the transaction. `:confirm qall` still does that, so the name says what is right.
    local confirms = vim.o.confirm
    vim.o.confirm = false
    local guard = vim.api.nvim_create_buf(false, false)
    vim.api.nvim_buf_set_name(guard, 'something that is not saved yet - Cancel keeps it, No loses it')
    vim.bo[guard].buftype = 'acwrite'
    vim.bo[guard].modified = true
    vim.api.nvim_create_autocmd('BufWriteCmd', {
      buffer = guard,
      callback = function()
        -- `:wqall` would leave otherwise.
        error('a transaction is open, or a result has changes', 0)
      end,
    })
    vim.schedule(function()
      vim.o.confirm = confirms
      for _, buffer in ipairs(hidden) do
        if vim.api.nvim_buf_is_valid(buffer) then
          vim.bo[buffer].modified = true
        end
      end
      -- Neovim shows the buffer that has kept it from leaving.
      if vim.api.nvim_win_is_valid(window) and vim.api.nvim_win_get_buf(window) ~= before then
        vim.api.nvim_win_set_buf(window, before)
      end
      vim.api.nvim_buf_delete(guard, { force = true })
      -- It also complains about that buffer and waits for Enter. The question says it better.
      local function go_on()
        local mode = vim.api.nvim_get_mode().mode
        if mode == 'r' or mode == 'rm' then
          vim.api.nvim_input('<CR>')
          vim.defer_fn(go_on, 20)
          return
        end
        vim.api.nvim_echo({ { '' } }, false, {})
        ask()
      end
      go_on()
    end)
  end,
})

--- Files with a connection look like tabs, so `:quit` closes one and shows the next. Nothing can
--- keep Neovim from closing the window, so another one takes its place just before. Returns
--- whether this is such a case.
local function close_tab(window)
  local buffers = require('querent.buffers')
  local buffer = vim.api.nvim_win_get_buf(window)
  if
    not require('querent.config').options.quit_closes_tab
    or not buffers.state[buffer]
    or #buffers.tabs() < 2
    or #vim.api.nvim_list_tabpages() > 1
  then
    return false
  end
  local same = vim.api.nvim_open_win(buffer, false, { split = 'above', win = window })
  local view = vim.api.nvim_win_call(window, vim.fn.winsaveview)
  local is_leaving = false
  local watch = vim.api.nvim_create_autocmd('ExitPre', {
    once = true,
    callback = function()
      -- It was `:quitall`.
      is_leaving = true
      pcall(vim.api.nvim_win_close, same, true)
    end,
  })
  vim.schedule(function()
    pcall(vim.api.nvim_del_autocmd, watch)
    if is_leaving or not vim.api.nvim_win_is_valid(same) then
      return
    elseif vim.api.nvim_win_is_valid(window) then
      -- Something else has kept the window.
      vim.api.nvim_win_close(same, true)
      return
    end
    vim.api.nvim_set_current_win(same)
    vim.fn.winrestview(view)
    buffers.close(buffer)
  end)
  return true
end

--- With only windows of Querent left, `:quit` in the last file should leave Neovim, or close the
--- tab page. So they close first, and come back if Neovim stays.
vim.api.nvim_create_autocmd('QuitPre', {
  group = 'querent.leave',
  callback = function()
    local window = vim.api.nvim_get_current_win()
    if util.role(window) or util.is_float(window) then
      return
    end
    local own, all = {}, {}
    for _, other in ipairs(vim.api.nvim_tabpage_list_wins(0)) do
      local role = util.role(other)
      if role then
        own[role] = { width = vim.api.nvim_win_get_width(other), height = vim.api.nvim_win_get_height(other) }
        table.insert(all, other)
      elseif other ~= window and not util.is_float(other) then
        return
      end
    end
    if close_tab(window) then
      return
    end
    local view = vim.fn.winsaveview()
    for _, other in ipairs(all) do
      vim.api.nvim_win_close(other, false)
    end
    bring_back = function()
      bring_back = nil
      if not vim.api.nvim_win_is_valid(window) then
        return
      end
      local sidebar, results = require('querent.sidebar'), require('querent.results')
      if own.sidebar then
        sidebar.show()
        vim.api.nvim_win_set_width(0, own.sidebar.width)
        vim.api.nvim_set_current_win(window)
      end
      local state = require('querent.buffers').state[vim.api.nvim_win_get_buf(window)]
      if own.results and state then
        results.open(state.session, vim.api.nvim_win_get_buf(window))
        local below = results.window()
        if below then
          vim.api.nvim_win_set_height(below, own.results.height)
        end
      end
      vim.api.nvim_win_call(window, function()
        vim.fn.winrestview(view)
      end)
    end
    vim.schedule(function()
      if not asking and bring_back then
        bring_back()
      end
    end)
  end,
})

return M
