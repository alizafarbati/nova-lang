# Nova agent runtime / v0.17

These commands run on the CLI host. Existing Nova syntax, C and WASM targets are unchanged. Use a trusted project directory as the working directory. The project owns a private-by-convention .nova-agent directory. It contains plaintext snapshots, memory, workflow outputs, counters, schedules and events. Exclude it from synchronization and source control. Never store secrets there. The host and provider processes have your account permissions. Use process isolation for untrusted projects. Run python scripts/agent_smoke.py after cargo build --release.

## v0.14 / Review a local change

From a scratch directory with nova on PATH, save the following as report.nova.

~~~nova
write_file("report.txt", "Review complete");
~~~

~~~powershell
$plan = nova plan report.nova | ConvertFrom-Json
$plan.result.files
# After inspecting the proposed contents
nova apply $plan.result.id --approve
nova undo $plan.result.id --approve
~~~

Plans expire after 15 minutes. They record the observed execution, source fingerprint, tracked inputs and previous and proposed file contents. Planning writes metadata to .nova-agent. It uses VM dry-run with project read/write roots, five seconds, five million operations and 32 MiB of accounted heap. Only UTF-8 regular files up to 4 MiB in existing directories are supported. Hidden paths and links are excluded. Network effects, directory creation and binary output cannot be committed.

Each replacement is atomic individually. Avoid concurrent writers. If interrupted during apply or undo, use nova recover ID --approve to restore previous contents. Conflicts require manual inspection. This does not restore metadata or reverse remote calls. Snapshots remain until removed by the operator.

Use nova fix FILE to preview a spelling suggestion from the editor engine. The --apply flag recompiles the candidate before replacing the source. Review suggestions first. This command writes directly and has no undo journal.

MCP stdio replies use JSON lines for line requests. Legacy Content-Length requests still receive framed responses.

## v0.15 / Remember and resume

~~~powershell
nova memory put amount 42 --if-rev 0 --ttl 3600
nova memory get amount
nova memory list
nova memory delete amount
~~~

Values are JSON. Revision 0 means insert if absent. Other revisions require an exact match. Storage is limited to 4 MiB. Expired entries are omitted and removed on the next mutation.

Save this as flow.json and put the referenced scripts in the project root.

~~~json
{"name":"demo","steps":[
  {"id":"left","file":"a.nova"},
  {"id":"right","file":"b.nova","retries":1},
  {"id":"sum","file":"sum.nova","needs":["left","right"]}
]}
~~~

Use print(20); in a.nova, print(22); in b.nova and print(int(args()[0])+int(args()[1])); in sum.nova. Run nova flow run flow.json. Use status, cancel or resume in place of run. Each workflow name has one checkpoint. Run replaces it. Resume reuses completed steps when the manifest, direct scripts and memory inputs match. Imported files are outside this fingerprint.

Steps run in sandboxed subprocesses, up to four per wave and 64 per graph. Each takes dependency stdout with trailing whitespace removed, then optional memory keys from a memory array as JSON arguments. Keep inputs small and non-sensitive. Output is capped at 16 KiB per step. Retries range from 0 to 3. Cancellation is cooperative between workers and retries. A running worker has a seven-second host timeout.

## v0.16 / Connect a provider

Use a trusted local MCP stdio server. An example provider.json follows. Replace the paths and tool name before use.

~~~json
{"command":"C:/absolute/provider.exe","args":[],"allow":["extract"],
 "account":"demo","budget":50,"cost":2,"model_tool":"extract"}
~~~

~~~text
nova tools list provider.json --approve
nova tools call provider.json extract args.json --approve
nova tools openapi api.json
nova ai extract provider.json invoice.txt schema.json --approve
~~~

Approval launches the configured executable with its inherited environment. Check the command and arguments. It may transmit data. The allow list controls dispatched tool names. The OpenAPI command reads a JSON operation catalog only. The client reads the first tools page and supports a small schema subset with required keys and primitive property types. No full JSON Schema validation, authentication manager or embedded model is provided.

Extraction passes text and schema_json strings to the configured tool. The provider must return structuredContent matching the requested object. An example schema is {"type":"object","required":["amount"],"properties":{"amount":{"type":"integer"}}}. A fixed credit reservation is charged per attempt before dispatch, including failures. It does not measure the provider bill. The offline mock is in scripts/agent_smoke.py.

## v0.17 / Operate jobs

~~~text
nova agent catalog
nova agent catalog print
nova agent run report.nova
nova agent run flow.json
nova agent status flow.json
nova agent logs
nova jobs add hourly flow.json 3600 --approve
nova jobs run-due
nova jobs list
nova jobs disable hourly
nova jobs enable hourly --approve
~~~

The compact catalog returns signatures and supports name or category filtering. MCP exposes nova_catalog with an optional filter. The one-shot agent command wraps plan, apply, undo, recover, fix, flow operations, memory, tools and ai. A .nova run produces a plan. A workflow run executes sandboxed steps. Event records include the command, time, run ID and outcome. Logs returns the latest 100 events.

Jobs are immediately due. Invoke run-due periodically in the same project from an external scheduler. Nova does not install a background service. Intervals use epoch seconds. Missed ticks coalesce and the next tick is reserved before execution. Inspect each result's ok field. After changes to the manifest or direct scripts, inspect the changes before re-enabling. Cancellation and undo cannot retract provider actions.
