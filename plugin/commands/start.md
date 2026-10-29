---
description: Start a Patchbay patch in this repo from a brief
argument-hint: "<what to do>"
allowed-tools: mcp__plugin_patchbay_patchbay__patches, mcp__plugin_patchbay_patchbay__patch, mcp__plugin_patchbay_patchbay__asks, mcp__plugin_patchbay_patchbay__handoff, mcp__plugin_patchbay_patchbay__start, mcp__plugin_patchbay_patchbay__answer
---

Start a Patchbay patch in the current repo with the `start` tool of the `patchbay` MCP server. The brief is:

$ARGUMENTS

Pass the brief as it is. Then say the patch's name and stop: the patch runs on its own, and an ask opens when it needs the owner.
