# Claude stream-json fixtures

Authored JSON examples based on the Python SDK at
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
