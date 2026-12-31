--- Errors at their place in a buffer: those that the engine sees while somebody types, and the one
--- with which a statement has failed. Neovim would show only the text of the last one in a line,
--- so this writes the words itself.
local M = {}

local failed = vim.api.nvim_create_namespace('querent.problems')
local texts = vim.api.nvim_create_namespace('querent.problems.texts')
--- Of the language server client, while there is one.
local typed

--- Whether the user has chosen a way to show the words of problems.
local function is_users()
  local has = vim.diagnostic.config() or {}
  return has.virtual_text or has.virtual_lines
end

local function configure(namespace)
  local options = {}
  -- The column of the signs comes and goes, and pushes the text aside.
  if vim.go.signcolumn == 'auto' then
    options.signs = false
  end
  vim.diagnostic.config(options, namespace)
end
configure(failed)

--- Shows the problems of a namespace too.
function M.watch(namespace)
  typed = namespace
  configure(namespace)
end

local function draw(buffer)
  vim.api.nvim_buf_clear_namespace(buffer, texts, 0, -1)
  if is_users() then
    return
  end
  local lines = {}
  local function add(namespace)
    for _, problem in ipairs(namespace and vim.diagnostic.get(buffer, { namespace = namespace }) or {}) do
      lines[problem.lnum] = lines[problem.lnum] or {}
      local list = lines[problem.lnum]
      -- What the database says about a place counts more than what the engine has guessed.
      local is_known = false
      for _, other in ipairs(list) do
        is_known = is_known
          or (problem.col <= other.col and (problem.end_col or problem.col) >= other.col)
      end
      if not is_known then
        table.insert(list, problem)
      end
    end
  end
  add(failed)
  add(typed)
  for line, list in pairs(lines) do
    if line < vim.api.nvim_buf_line_count(buffer) then
      if list[1].namespace ~= failed then
        table.sort(list, function(one, other)
          return one.col < other.col
        end)
      end
      local text = '■ ' .. list[1].message:gsub('%s*\n%s*', ' ')
      if #list > 1 then
        text = ('%s (and %d more)'):format(text, #list - 1)
      end
      vim.api.nvim_buf_set_extmark(buffer, texts, line, 0, {
        virt_text = { { '     ' }, { text, 'DiagnosticVirtualTextError' } },
        virt_text_pos = 'eol',
        hl_mode = 'combine',
      })
    end
  end
end

--- Shows why a statement has failed: `line` and `column` from 0, and `message`. Nothing takes it
--- away.
function M.set(buffer, problem)
  if not vim.api.nvim_buf_is_valid(buffer) then
    return
  elseif not problem then
    vim.diagnostic.reset(failed, buffer)
    return
  end
  vim.diagnostic.set(failed, buffer, {
    {
      lnum = problem.line,
      col = problem.column,
      end_lnum = problem.line,
      end_col = problem.column + 1,
      severity = vim.diagnostic.severity.ERROR,
      source = 'querent',
      message = problem.message,
    },
  })
end

--- Where the last statement has failed: line and column from 0.
function M.failed(buffer)
  local problem = vim.diagnostic.get(buffer, { namespace = failed })[1]
  if problem then
    return problem.lnum, problem.col
  end
end

local function is_ours(buffer)
  return vim.api.nvim_buf_is_loaded(buffer) and vim.b[buffer].querent ~= nil
end

local group = vim.api.nvim_create_augroup('querent.problems', {})

vim.api.nvim_create_autocmd('DiagnosticChanged', {
  group = group,
  callback = function(event)
    -- Half a word is always wrong, so this waits as Neovim does.
    if is_ours(event.buf) and vim.api.nvim_get_mode().mode:sub(1, 1) ~= 'i' then
      draw(event.buf)
    end
  end,
})

vim.api.nvim_create_autocmd('InsertLeave', {
  group = group,
  callback = function(event)
    if is_ours(event.buf) then
      draw(event.buf)
    end
  end,
})

return M
