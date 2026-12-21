if vim.treesitter and vim.treesitter.start then
  local ok, err = pcall(vim.treesitter.start, 0, "dfl")
  if not ok then
    vim.notify("DFL: не удалось запустить Tree-sitter: " .. tostring(err), vim.log.levels.WARN)
  end
end
