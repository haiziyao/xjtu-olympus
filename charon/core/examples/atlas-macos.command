#!/bin/zsh
set -eu
cd "${0:A:h}/../../.."
export PATH="$HOME/.cargo/bin:$PATH"
if [[ "${1:-}" == --recover ]]; then
  exec /usr/bin/sudo /usr/bin/python3 -IBu charon/core/examples/openlife_macos.py - --recover
fi
cargo build --offline -p charon-runtime
echo 'Charon · Atlas 服务验收。先在独立回环上验证真实服务，再确认是否接入日常浏览器。Ctrl+C 停止并清理。'
exec /usr/bin/sudo /usr/bin/python3 -IBu charon/core/examples/openlife_macos.py - --atlas --interactive
