---
status: proposed
date: 2027-01-02
superseded-by:
---

# ADR 0153: An agent run reads only the chat it was started from

## Context

"Answer this" and "Build this" start an agent on a message. Until now the run could read every chat the user allowed in "MCP and CLI", although it needs one. What people write in a chat can try to give the agent instructions. The less the agent can reach, the less such a text can do.

Options: keep all allowed chats, ask before every other chat, or give the run its own chat only.

## Decision

- **Default:** a run reads and writes only in the chat it was started from. Other chats, channels and meetings look as if they did not exist, in the MCP tools, in the events and for the `teams` command with the credential of the run.
- **Same session:** when you send a message of another chat into the session of an earlier run, the agent reaches both chats. It knows the content of both anyway.
- **Choice:** the action has the switch "Read all allowed chats". It is off, also in actions that exist already.
- **How:** the run has a credential of its own. The server answers it with a limited view of the same data, so a new tool is limited without extra code.
- Agents that the user starts outside the app are not runs. They keep the access set in "MCP and CLI". The same holds for an agent that takes no configuration from the app, such as Hermes Agent and DeepSeek Harness.

Why, and who else does it:

- OWASP asks for the minimum permissions for what an agent can call ([LLM06:2025 Excessive Agency](https://genai.owasp.org/llmrisk/llm062025-excessive-agency/)).
- GitHub gives the Copilot cloud agent read access to the current repository only. More has to be set up ([MCP and Copilot cloud agent](https://docs.github.com/en/copilot/concepts/agents/cloud-agent/mcp-and-cloud-agent)).
- Asking before every other chat would stop a run that works in the background.

## Consequences

- An action of your own that looks through other chats needs the switch once.
- The default prompts name other chats only when the run may read them.
- This is a limit on what the app gives to the run, not a sandbox. An agent that may read the files of the user can also read the credential in the configuration of other agents, and with it every allowed chat. Use the tool limits of the agent for that.
