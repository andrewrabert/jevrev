set default-list := true

# Sync the dependencies.
setup:
    uv sync --frozen --all-extras --all-groups

# Reformat and auto-fix the working tree.
lint:
    uv run ruff format
    uv run ruff check --fix

# Run the unit tests against the working tree.
test:
    uv run coverage run
    uv run coverage report
