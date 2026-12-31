--- Formatting is the language server's work, so `gq` and `vim.lsp.buf.format()` are enough. This
--- only tells it what the protocol has no place for.
local config = require('querent.config')

local M = {}

local METHODS = { ['textDocument/formatting'] = true, ['textDocument/rangeFormatting'] = true }

--- The parameters of a request, with the width of the buffer and the case of keywords for one that
--- formats. Others come back as they are.
function M.complete(method, params)
  if not METHODS[method] or type(params) ~= 'table' then
    return params
  end
  local buffer = vim.uri_to_bufnr(params.textDocument.uri)
  local width = vim.bo[buffer].textwidth
  local options = vim.tbl_extend('keep', params.options, {
    textWidth = width > 0 and width or nil,
    keywordCase = config.options.keyword_case,
  })
  return vim.tbl_extend('force', params, { options = options })
end

return M
