# LLM gateway runbook

`kod-llm-proxy` is the LLM gateway: the only holder of the model key. It serves the Anthropic Messages API on `/v1/messages` and `/v1/messages/count_tokens`. Offline `kod-eval run` starts one gateway container per case using static `runs.json`; the standalone binary is built by `images/proxy/Dockerfile`. Connected [`kod-host`](kod-host-runbook.md) embeds the same router with dynamic registration, irreversible revocation and durable reservation/settlement callbacks to the dispatcher store. [Connected acceptance](connected-runbook.md) verifies the composed path.

## What you configure

Every file and variable is checked at start. A bad value stops the gateway; nothing has a hidden default except the limits marked below.

| Variable | Meaning |
| --- | --- |
| `KOD_API_KEY` | The provider key. Only in the gateway's environment, never in a file the sandbox can read. |
| `KOD_CHATGPT_LOGIN` | Instead of `KOD_API_KEY`: the sign-in file from `kod-host chatgpt login`, to use a ChatGPT plan (see below). `KOD_UPSTREAM` is then `https://api.openai.com`. |
| `KOD_UPSTREAM` | The provider base URL. |
| `KOD_ENDPOINT` | The endpoint name the routing policy must allow. `kod-eval` uses `placeholder`. |
| `KOD_ALLOWED_MODELS` | Comma-separated model ids. Each needs a price. |
| `KOD_PRICES` | Path to `prices.json`. |
| `KOD_RUNS` | Path to `runs.json`. |
| `KOD_POLICY_DIR` | The policy directory (`policy/`). |
| `KOD_AUDIT_DB` | The audit database ([audit runbook](audit-runbook.md)). |
| `KOD_LISTEN` | Default `0.0.0.0:8080`. |
| `KOD_ALLOWED_PATHS` | Default both paths; a non-empty subset of them. |
| `KOD_MAX_TOKENS` | Largest `max_tokens` a request may ask for. Default 8192. |
| `KOD_MAX_BODY` | Request body bytes. Default 4 MiB. |
| `KOD_MAX_REQUESTS` | Requests per run, refused ones included. Default 200. |
| `KOD_MAX_CONCURRENT` | In-flight requests per run. Default 2. |

The limits must be whole numbers above zero.

`prices.json` maps each allowed model to micro-USD per million tokens:

    {"<model id>": {"input": 3000000, "output": 15000000, "cache_write": 3750000, "cache_read": 300000}}

Take the numbers from the provider's price page. A model without a price stops the start.

`runs.json` maps a run token to its run and budget. A token is at least 32 lower-case hex characters. Run ids are unique.

    {"<token>": {"id": "r1", "ticket": "PAY-123", "repo": "acme/payments",
                 "data_classes": ["placeholder"], "max_tokens": 2000000,
                 "max_cost_micro_usd": 5000000}}

Both budgets must be above zero. The standalone binary reads this file at start; `kod-eval` writes it from `--prices`, `--run-max-tokens` and `--run-max-cost-micro-usd`. Connected runs use the host-only `RunRegistry` instead: identical registrations preserve spend, changed or tombstoned IDs are refused, and no registration HTTP route is exposed. Local revocation cancels queued and active forwarding; it cannot promise that a remote provider immediately stops billing. Unknown dispatched usage retains the full reservation.

## ChatGPT plan

The gateway can pay with a ChatGPT Plus or Pro plan instead of an API key, through OpenAI's [Sign in with ChatGPT for open-source and locally hosted apps](https://developers.openai.com/siwc/token-sharing-open-source). Registration is self-serve; nothing has to be approved by OpenAI first.

- **Sign-in.** `kod-host chatgpt login --config <file>` opens the browser, takes the OAuth code with PKCE on `http://127.0.0.1:1455/auth/callback`, and writes the sign-in (issued client id, host id, access and refresh tokens) to `model.api_key_file`, mode 0600. The first sign-in registers kod as `dynamic_agent_client`; later ones reuse the issued client id. `kod-host init` offers to do this when you pick the ChatGPT plan. On a config set up for another provider, `chatgpt login` offers to switch it: it signs in, lists your plan's models, and points the config at the plan, with the sign-in in `chatgpt.json` beside the old key file and zero prices in `chatgpt-prices.json` beside the old prices. The old key and prices files are left alone, so switching back means pointing `model` at them again.
- **Refresh.** The access token lasts an hour. The gateway refreshes it five minutes before it expires and saves the new record (the refresh token rotates on every refresh) before using it. If the refresh token has ended, requests are refused with 503 `upstream_error` and a reason that says to run `kod-host chatgpt login` again; then restart the host.
- **Translation.** The agent still speaks the Messages API. The gateway checks the request exactly as for an API key, then sends it to `POST /v1/responses` with `store: false` and `stream: true` (the route requires both): `system` becomes `instructions`, `tool_use` and `tool_result` become `function_call` and `function_call_output`, images stay inline. Sampling fields the route doesn't take (`temperature`, `top_p`, `top_k`, `metadata`) and prompt-cache markers are dropped; thinking blocks from earlier turns are dropped too. `stream: true` and `stop_sequences` are refused. The gateway reads the whole event stream and answers with one Messages API response from `response.completed`, with the usage it reported.
- **Paths.** Only `/v1/messages`; `count_tokens` has no plan route and gets 403.
- **Budgets.** The route takes no output cap, so `max_tokens` is not passed on. The reservation still bounds each request, and a response past it halts the run as usual. Plan usage has no per-token price, so `prices.json` holds zeros and only the token and request budgets bind; the plan's own limits (and any weekly cap you set for kod at chatgpt.com/settings/usage) apply on top.
- **Plan errors.** `subscription_sharing_usage_limit_exceeded` comes back as 429, `subscription_sharing_usage_unavailable` as 503, eligibility and scope errors as 403, each with an Anthropic-style error body. OpenAI never switches a refused request to API billing.
- **Policy.** The routing policy sees `auth_mode: chatgpt_plan`. `policy/agent.rego` allows it for `model_request` like `api_key`; a policy directory installed before this change refuses it until that file is updated.

## How a run reaches it

The runner's base URL is `http://<gateway>/r/<token>`. The token is the run's identity and its only credential. An unknown token gets 401 and no log line. Keep `runs.json` out of any sandbox mount.

## Budgets

A request reserves its worst case (body bytes plus slack as input, `max_tokens` as output, at the dearest input rate) before it is forwarded. When the response ends it settles to the reported usage. Concurrent requests cannot together pass the budget. Tokens count input, output and both cache fields.

- Over the token or cost budget: the request is refused (403 `over_spend`).
- A response that cost more than its reservation is charged and halts the run: every later request gets 403 `halted`.
- Request count over `KOD_MAX_REQUESTS`: 429, then silence.
- Requests past `KOD_MAX_CONCURRENT` for a run wait for a free slot.

## Failure behaviour

The gateway refuses rather than forwards when it cannot decide or record.

| Case | Result |
| --- | --- |
| Routing policy denies the run's data class, endpoint or model | 403 `deny_route` or `deny_model` |
| Prompt capture cannot be written to the audit log | 503 `audit_error`, nothing forwarded |
| Output capture cannot be written | the run is halted |
| Upstream unreachable | 503 `upstream_error` |
| Body has a field, content block or beta header the gateway cannot price or see | 400 `deny_shape` |
| Policy or audit log fails to load | the gateway does not start |

Every refusal and every halt is a `run_audit` record. Log lines are JSON on stdout with the run id: one per request within the budget, and a `usage` line when a response ends. Prompts and outputs are redacted before they are stored and cut at 128 KiB (length and sha256 are kept).

## Operating it

- Rotate the key: restart the gateway with the new `KOD_API_KEY`. For a ChatGPT plan, run `kod-host chatgpt login` again and restart; disconnect kod in ChatGPT's settings to revoke it.
- Stop a run: remove it from `runs.json` and restart, or use the kill switch (`kod-eval stop` for eval runs; the dispatcher's kill switch for connected runs, see the [dispatcher runbook](dispatcher-runbook.md)).
- Check spend: read the `usage` lines.
