<!-- [SOT:docs:user-pages] Providers and keys. -->
# Providers and keys

A provider is a service that answers model requests. teff knows a catalogue of providers and also takes a custom endpoint.

## Add a provider

```text
teff provider add <id>
teff provider check <id>
teff provider list
teff provider rm <id>
```

`<id>` is a catalogue ID. `add` takes the key from the provider's environment variable or the keychain, or asks for it with input hidden, then checks the provider. `check` lists the models, probes each wire format with one tool request and stores what it found; `--model` picks the model to probe and `--refresh-catalogue` fetches the catalogue first. `list` shows each configured provider, where its key comes from and the last check. `rm` removes the provider's settings and keychain entry (`--yes` skips the question).

For an endpoint the catalogue does not list, choose a new ID and give its address and wire format:

```text
teff provider add <id> --base-url <url> --format chat_completions
```

The formats are `chat_completions`, `responses`, `messages`, `gemini` and `decisions`. The last is for a typed-decision endpoint, not for chat; see [decisions.md](decisions.md).

In a session, `/providers` (also `/login`) does the same from a dialog.

## Models

`teff setup` offers a provider and a default model. To set the model later:

```text
teff config workflow.roles.default <provider/model>
```

A role without a list of its own falls back to it; the [settings profile](workflows.md#settings-profile) can send some roles to another model first. `/model` changes models in a session.

## Where keys are kept

Keys are never written to `config.toml` or `workflow.toml`. teff looks for a key in this order:

1. the provider's environment variable;
2. the OS keychain, under the service name `teff`;
3. `credentials.json` in the teff home folder (created with mode 0600 on Linux and macOS).

A new key goes to the keychain. If the keychain refuses it, teff writes it to the credentials file and says so.

## Named keys and failover

A provider can hold several keys, each with a name. In the `/providers` dialog you add, delete and switch keys. A key is shown only as an 8-character tag. A key cannot be renamed: delete it and add it again. A `key-names.json` file in the teff home folder records the names and the active one, never a key.

Failover is off by default. Turn it on for one provider:

```text
teff config providers.<id>.key_failover true
```

When the active key is rate limited, teff moves to the next stored key and skips the limited one for 60 seconds. A provider with one key never switches.

`/wipe-credentials` deletes every stored key and custom provider. Only you can run it.

## Unattended setup

Set the provider's key environment variable before you add it, and nothing is asked. The catalogue names the variable for each provider. For a custom provider, set the variable name yourself with `providers.<id>.key_env`.

```text
teff provider add <id>
teff config workflow.roles.default <provider/model>
teff doctor
```

## Settings of a provider

| Key | Meaning |
|---|---|
| `providers.<id>.base_url` | Endpoint of a custom provider |
| `providers.<id>.format` | Wire format of a custom provider |
| `providers.<id>.key_env` | Name of the environment variable that holds the key |
| `providers.<id>.rpm` | Requests per minute; unset disables pacing |
| `providers.<id>.window` | Plan window used when no reset header arrives |
| `providers.<id>.key_failover` | Switch keys when the active one is rate limited |

The full list is in [settings.md](settings.md).

## The local model commands are gone

Earlier versions ran decision models on your machine. There is no local model now: the model management commands and the old `local` section were removed. A file that still holds the old `local` section is refused; run `teff config upgrade` to move the settings that still exist (`--dry-run` shows what it would do, and it keeps a `.bak` copy). A consent you gave for remote decisions is not carried over: answer the question again. See [ADR 0049](adr/0049-removed-keys-and-the-upgrade-command.md) for the other removed keys.
