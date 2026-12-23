case "${SHELL:-}" in
  */zsh) profile="$HOME/.zshrc" ;;
  */bash) profile="$HOME/.bashrc"; [ "$(uname -s)" != Darwin ] || profile="$HOME/.bash_profile" ;;
  */fish) profile="$HOME/.config/fish/conf.d/lianyin.fish" ;;
  *) profile="$HOME/.profile" ;;
esac
mkdir -p "$(dirname "$profile")"
case "$profile" in
  *.fish) path_line='fish_add_path "$HOME/.local/bin"' ;;
  *) path_line='export PATH="$HOME/.local/bin:$PATH"' ;;
esac
if ! grep -Fqx "$path_line" "$profile" 2>/dev/null; then
  printf '\n%s\n' "$path_line" >> "$profile"
fi
