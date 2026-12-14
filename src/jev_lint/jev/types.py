"""Types of the models of TypeSafe's API."""

import typing as t

import pydantic
import typesafe_sdk

__all__ = [
    'ApiKey',
    'Ask',
    'Criteria',
    'Instructions',
    'Model',
    'Probability',
    'Query',
    'State',
    'TypesafeUrl',
    'typesafe_url',
]

# An http or https URL of TypeSafe's API, such as its base URL, its path kept
# as given.
type TypesafeUrl = t.Annotated[
    pydantic.HttpUrl, pydantic.UrlConstraints(preserve_empty_path=True)
]

type ApiKey = t.Annotated[
    pydantic.SecretStr, pydantic.StringConstraints(min_length=1)
]

type Model = t.Annotated[str, pydantic.StringConstraints(min_length=1)]

# How likely, from 0 to 1, a question's statement is true.
type Probability = t.Annotated[float, pydantic.Field(ge=0, le=1)]

_URL_VALIDATOR: pydantic.TypeAdapter[TypesafeUrl] = pydantic.TypeAdapter(
    TypesafeUrl
)


def typesafe_url(value: str) -> TypesafeUrl:
    """value as a TypesafeUrl; pydantic.ValidationError when it is not
    one."""
    return _URL_VALIDATOR.validate_python(value)


type _NonBlankText = t.Annotated[
    str, pydantic.StringConstraints(pattern=r'\S')
]


class State(pydantic.BaseModel):
    """What jev judges queries against. A subclass serializes as jev is given
    it: text, or a JSON object."""

    model_config = pydantic.ConfigDict(frozen=True)

    def __hash__(self) -> int:
        # Equal as jev is given it, so a subclass's lists need not hash.
        return hash(self.model_dump_json())


class Instructions(pydantic.BaseModel):
    model_config = pydantic.ConfigDict(frozen=True)

    task: _NonBlankText
    flags: str


class Criteria(pydantic.BaseModel):
    model_config = pydantic.ConfigDict(frozen=True)

    true: str
    false: str


class Query(pydantic.BaseModel):
    """A question jev answers with how likely it is true of a state."""

    model_config = pydantic.ConfigDict(frozen=True)

    instructions: Instructions
    criteria: Criteria | None = None

    def to_typesafe(self) -> typesafe_sdk.Noul:
        """The query as TypeSafe's SDK sends it."""
        return typesafe_sdk.Noul(
            instructions=self.instructions.model_dump(mode='json'),
            criteria=None
            if self.criteria is None
            else typesafe_sdk.NoulCriteria(
                true=self.criteria.true, false=self.criteria.false
            ),
        )


class Ask(pydantic.BaseModel):
    """A query to ask jev about a state."""

    model_config = pydantic.ConfigDict(frozen=True)

    state: State
    query: Query
