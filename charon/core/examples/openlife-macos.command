#!/bin/zsh
set -eu
cd "${0:A:h}/../../.."
export PATH="$HOME/.cargo/bin:$PATH"
html="../XJTU-Launcher/tools/orangepi-welcome/index.html"
test -f "$html" || { echo "找不到 $html"; exit 1; }
cargo build --offline -p xjtu-charon-core --example openlife --features dns-server,https
echo "新建临时独立回环地址，仅在该地址监听 443。退出时清理。"
case "${1:-}" in
  "") echo "单次自检，不更改钥匙串和代理设置。" ;;
  --interactive) echo "先自检，只有自检通过后在本终端输入 YES 才会临时信任证书、添加该域名的 Wi-Fi 代理例外。" ;;
  --system-integration) echo "临时信任 openlife.hub.xjtu.cn 的证书并为该域名追加 Wi-Fi 代理例外，按 Ctrl+C 停止。" ;;
  *) exit 2 ;;
esac
exec /usr/bin/sudo /usr/bin/python3 -IBu charon/core/examples/openlife_macos.py "$html" "$@"
