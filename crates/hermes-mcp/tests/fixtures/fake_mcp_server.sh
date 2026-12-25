#!/bin/sh
# Fake MCP stdio server: one JSON-RPC message per line, one tool named `echo`.
while IFS= read -r line; do
    id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$line" in
    *'"method":"initialize"'*)
        printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}}}\n' "$id"
        ;;
    *'"method":"tools/list"'*)
        # A notification and a server ping arrive before the answer, as real servers do.
        printf '{"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"listing"}}\n'
        printf '{"jsonrpc":"2.0","id":"ping-1","method":"ping"}\n'
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"never","description":"Never answers","inputSchema":{"type":"object"}}]}}\n' "$id"
        ;;
    *'"name":"never"'*) ;;
    *'"method":"tools/call"'*)
        text=$(printf '%s' "$line" | sed -n 's/.*"text":"\([^"]*\)".*/\1/p')
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"echo: %s %s"}]}}\n' "$id" "$text" "$FAKE_MCP_SUFFIX"
        ;;
    esac
done
