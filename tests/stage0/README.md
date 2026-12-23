# Executable Stage 0 contract checks

Run the following from the repository root in an isolated Python environment. The requirements pin the tools used for contract verification. These checks do not require a Hub, provider account or product implementation.

```text
python -m pip install -r tests/stage0/requirements.txt
python -B tests/stage0/check_contracts.py
```

The document check rejects duplicate keys, validates OpenAPI 3.1 and standalone JSON Schemas, verifies operation IDs and local file references, and checks the exact concept and E2E trace IDs. It does not produce API responses or assert product behavior. [OpenAPI validator](https://openapi-spec-validator.readthedocs.io/en/latest/python.html) · [JSON Schema validator](https://python-jsonschema.readthedocs.io/en/stable/validate/)

The Ubuntu native job in [Product CI](../../.github/workflows/product-ci.yml) runs the document check and these static parity checks using the same pinned requirements.

```text
python -B tests/stage0/test_route_parity.py
python -B tests/stage0/check_route_parity.py
```

The inventory compares explicit Hub route declarations with OpenAPI and checks REST targets for the Hub's HTTP MCP fixture catalog. The default mode allows explicit known gaps and fails on new missing routes, explicit production method/path pairs absent from OpenAPI, missing fixture REST targets, stale baseline entries, or extraction errors. Append `--strict` locally to fail on known gaps too. Runtime routing, handler behavior, and production MCP support require separate evidence.

The [isolated Ubuntu workflow](../../.github/workflows/stage-0-contracts.yml) loads the candidate DDL into a fresh PostgreSQL 18.7 service named `aw_stage0_contracts`. It exercises a cross-tenant foreign-key rejection and a replay-horizon constraint in a rolled-back transaction. Inspect the workflow revision and logs to establish observed database evidence. Use only disposable databases for these statements.

Separate [verification PoCs](../../verification/tech-stack/README.md) test selected dependency and protocol behaviors. The product acceptance suite requires the future product runtime and is never counted as a Stage 0 pass.
