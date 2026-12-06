# Claude stream-json fixtures

Authored protocol examples based on the Python SDK at
[6a1d71ee3c28fb5d01bd4a8fe5e6fdcf41ba4981](https://github.com/anthropics/claude-agent-sdk-python/tree/6a1d71ee3c28fb5d01bd4a8fe5e6fdcf41ba4981).
They use local sample text and identifiers.

- `_internal/query.py`: outbound initialize and interrupt, inbound control routing
  and cancellation, and both nested control response forms.
- `client.py`: user content, session ID and null parent tool ID.
- `types.py`: system init, partial stream and result payloads, and permission requests.
- [TypeScript initialization and command types](https://code.claude.com/docs/en/agent-sdk/typescript#sdkcontrolinitializeresponse):
  command and model catalog entries carried in the nested initialize result.
- [Approval and question input](https://code.claude.com/docs/en/agent-sdk/user-input):
  the AskUserQuestion input and answer mapping.

`protocol.json` contains the fixed envelopes. `lifecycle.json` uses the task and session-state shapes in the pinned SDK's `types.py`, `_internal/query.py`, and `tests/test_run_end_subprocess.py`.

`fake-claude.cjs` drives the same stdin/stdout dialogue on both platforms. Unix starts it through `fake-claude.sh`. Windows starts it through `node.exe`. The harness clears the child environment and sets fixture values and a temporary working directory.

The `supports_updated_input` flag in the edit scenario exercises Matou's explicit opt-in branch. The default fixture matches the SDK permission type, which has no such flag. Permission suggestions use SDK permission updates without UI IDs. The hook fixture puts a correlation hint in the hook's output string. Only the control request asks the adapter for a reply.
