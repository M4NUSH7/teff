# Chat Completions fixtures

Written from the OpenAI Chat Completions streaming format and the OpenRouter
documentation (prompt caching; reasoning tokens: the streamed `reasoning_details` shape,
`prompt_tokens_details.cached_tokens` and `cache_write_tokens`, usage `cost`). Values are
invented; shapes follow the documentation.

Recording real streams: `TEFF_RECORD=1 cargo test -p teff-provider --test record` with the
provider's key in the environment. Recorded files land in `recorded/`, keys stripped.
