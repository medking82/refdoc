#!/bin/sh
# Offline check: local queries must not open any network socket.
# Traces socket/connect syscalls with strace and fails on any AF_INET/AF_INET6 socket.
set -eu
BIN="$(dirname "$0")/../target/release/refdoc"
LOG="$(mktemp)"
trap 'rm -f "$LOG"' EXIT
run() {
  strace -f -qq -e trace=socket,connect -o "$LOG" "$BIN" "$@" >/dev/null
  if grep -E 'AF_INET6?|sin_port' "$LOG" >/dev/null; then
    echo "NETWORK USED: $*"; cat "$LOG"; exit 1
  fi
}
run query_official '{"product":"nextjs","query":"revalidatePath"}'
run query_official '{"product":"redis","query":"set a key only if it does not exist with an expiration"}'
run query_official '{"product":"python","query":"异步任务组 asyncio TaskGroup"}'
run query_docs "{\"path\":\"$(cd "$(dirname "$0")/.." && pwd)\",\"package\":\"serde\",\"ecosystem\":\"cargo\",\"query\":\"Deserialize\"}"
echo "offline: 4 queries, no network sockets"
