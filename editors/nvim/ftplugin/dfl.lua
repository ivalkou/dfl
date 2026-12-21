-- Load the tree-sitter-scheme parser under the "dfl" language name so that
-- queries/dfl/highlights.scm (which inherits scheme) is used for .dfl files.
local parser = vim.api.nvim_get_runtime_file("parser/scheme.so", false)[1]
if parser then
  vim.treesitter.language.add("dfl", { path = parser, symbol_name = "scheme" })
end

local ok, err = pcall(vim.treesitter.start, 0, "dfl")
if not ok then
  vim.notify("DFL: failed to start Tree-sitter highlighting: " .. tostring(err), vim.log.levels.WARN)
end
