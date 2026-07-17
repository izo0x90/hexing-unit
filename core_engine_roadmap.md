# Core Engine Roadmap

## Dual-Mode Core Engine Architecture
At the foundation lies a decoupled, headless core engine that can be run under two distinct top-level interfaces:
1. **Human Interface Mode:** The current highly responsive Terminal UI (TUI) with signal-driven event loops and Vim-style interactive navigation.
2. **Agent Interface Mode (MCP Server):** A Model Context Protocol (MCP) interface allowing LLM agents to interact with files programmatically, query search states, and extract file chunks over standard JSON-RPC.

## Advanced Agentic Tools & Search Capabilities
Under Agent Mode, the engine exposes a powerful suite of stateful and precise tool primitives to LLM clients:
* **Stateful Grep Searches:** Keeps search history, active queries, results vectors, and navigation offsets persistent in the engine context across tool invocations.
* **Precise Context Chunking:** Tools to pull targeted context windows, such as *"retrieve $N$ sections around grep match $X$, with $C$ bytes/lines of surrounding padding text."*
* **Hierarchical Evaluation (Subagent Spawning):** A nested orchestration framework where the primary agent can direct the engine to launch fast, parallel evaluator subagents to filter raw candidates, prune false positives, and return only validated matches.

## Pluggable Structural & Binary Extensions
The core is architected as an extensible pipeline to parse and query complex, structured file formats:
* **Data Serialization Parsers:** Dynamic, memory-efficient decoding and structured inspection of **JSON** structures and binary **Protocol Buffers (Protobuf)**.
* **Abstract Syntax Tree (AST) Queries:** Deep integration with **Tree-sitter** to parse source code into abstract syntax trees, enabling structural syntax highlighting, symbol navigation, and semantic code-search queries.
