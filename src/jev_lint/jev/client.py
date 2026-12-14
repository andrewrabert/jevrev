"""TypeSafe's API, through its SDK."""

import asyncio
import math
import random
import typing as t
from collections import abc

import httpx2
import pydantic
import typesafe_sdk

import jev_lint.jev.cache

from . import types

# Jev's context window in tokens, estimated as a payload's bytes over 4.
_MAX_CONTEXT_TOKENS = 32_000

_PROBABILITY_VALIDATOR: pydantic.TypeAdapter[types.Probability] = (
    pydantic.TypeAdapter(types.Probability)
)


# What the SDK retries itself: its default statuses less 429, a rate limit,
# which Client retries with its RateLimitRetry.
_SDK_RETRY = typesafe_sdk.RetryPolicy(http_statuses={408, *range(500, 600)})


class UserError(Exception):
    pass


class RateLimitRetry(pydantic.BaseModel):
    """How a request that jev rate limits is retried: at most count times,
    each after the wait the response's Retry-After gives, else after a backoff
    that doubles from initial seconds up to most seconds, less a random part
    of up to half. The retries stop before their waits pass budget seconds in
    total."""

    model_config = pydantic.ConfigDict(frozen=True)

    count: pydantic.NonNegativeInt = 20
    initial: pydantic.PositiveFloat = 1.0
    most: pydantic.PositiveFloat = 60.0
    budget: pydantic.PositiveFloat = 900.0

    def backoff(self, retry: int) -> float:
        """The seconds to wait before retry, from 1, when the response gives
        no wait."""
        delay = min(self.most, self.initial * 2.0 ** min(retry - 1, 64))
        return random.uniform(delay / 2, delay)  # noqa: S311 - not cryptography


class TooLarge(Exception):
    """Asks that cannot fit jev's context window, even alone."""

    def __init__(self) -> None:
        super().__init__(
            f'the query cannot fit the {_MAX_CONTEXT_TOKENS}-token limit with '
            'the state'
        )


class RequestFailed(Exception):
    """The request that asked some asks failed."""


class AskResult:
    """The outcome of some asks."""

    def __init__(
        self,
        asks: frozenset[types.Ask],
        outcome: abc.Mapping[types.Ask, types.Probability] | Exception,
    ) -> None:
        self.asks = asks
        self._outcome = outcome

    def result(self) -> dict[types.Ask, types.Probability]:
        """jev's probability for each ask that its query is true of its state;
        TooLarge when the asks cannot fit jev's context window even alone,
        RequestFailed when their request failed."""
        if isinstance(self._outcome, Exception):
            raise self._outcome
        return dict(self._outcome)


class _Request(pydantic.BaseModel):
    """One request as it goes to jev: its queries by the names it gives
    them."""

    model: types.Model
    state: types.State
    queries: t.Annotated[dict[str, types.Query], pydantic.Field(min_length=1)]

    @classmethod
    def of(
        cls,
        model: types.Model,
        state: types.State,
        queries: abc.Iterable[types.Query],
    ) -> _Request:
        """The request of queries, each named by its position, from 1, as
        q1."""
        return cls(
            model=model,
            state=state,
            queries={f'q{n}': query for n, query in enumerate(queries, 1)},
        )

    def fits(self) -> bool:
        """Whether the request fits jev's context window."""
        tokens = (
            len(
                self.model_dump_json(
                    exclude_none=True, serialize_as_any=True
                ).encode()
            )
            // 4
        )
        return tokens + 1 <= _MAX_CONTEXT_TOKENS


class Client:
    """Asks jev queries about states on TypeSafe's API at base_url, with model,
    within its limit of requests in flight across every ask."""

    # Where TypeSafe's API is, and the model it answers with, unless told
    # otherwise.
    DEFAULT_BASE_URL: t.ClassVar[types.TypesafeUrl] = types.typesafe_url(
        typesafe_sdk.constants.DEFAULT_BASE_URL
    )
    DEFAULT_MODEL: t.ClassVar[types.Model] = (
        typesafe_sdk.constants.DEFAULT_MODEL
    )

    def __init__(
        self,
        api_key: types.ApiKey,
        base_url: types.TypesafeUrl,
        timeout: pydantic.PositiveFloat,
        model: types.Model,
        concurrency: pydantic.PositiveInt,
        cache: jev_lint.jev.cache.Cache | None = None,
        rate_limit_retry: RateLimitRetry | None = None,
    ) -> None:
        self.api_key = api_key
        self.base_url = base_url
        self.timeout = timeout
        self.model = model
        self.cache = cache
        self.rate_limit_retry = rate_limit_retry or RateLimitRetry()
        self._gate = asyncio.Semaphore(concurrency)

    def _cached(
        self, state: types.State, query: types.Query
    ) -> types.Probability | None:
        """The cache's probability for query about state; None when there is
        no cache or it has none."""
        if self.cache is None:
            return None
        return self.cache.get(self.base_url, self.model, state, query)

    def _batches(
        self,
        state: types.State,
        queries: abc.Iterable[types.Query],
        too_large: set[types.Ask],
        cached: dict[types.Ask, types.Probability],
    ) -> list[list[types.Query]]:
        """queries about state, in as few batches as fit jev's context window.
        Each query too large to ask even alone goes to too_large instead, and
        each the cache answers goes to cached."""
        batches: list[list[types.Query]] = []
        for query in sorted(
            queries, key=lambda query: query.model_dump_json()
        ):
            ask = types.Ask(state=state, query=query)
            if not _Request.of(self.model, state, [query]).fits():
                too_large.add(ask)
            elif (probability := self._cached(state, query)) is not None:
                cached[ask] = probability
            elif (
                batches
                and _Request.of(
                    self.model, state, [*batches[-1], query]
                ).fits()
            ):
                batches[-1].append(query)
            else:
                batches.append([query])
        return batches

    async def ask(
        self, asks: abc.Set[types.Ask]
    ) -> abc.AsyncIterator[AskResult]:
        """The results of asks, each as it comes: first one of those too large
        to ask even alone and one of those the cache answers, then one per
        request of the rest, which are asked per state in as few requests as
        fit jev's context window."""
        by_state: dict[types.State, list[types.Query]] = {}
        for ask in asks:
            by_state.setdefault(ask.state, []).append(ask.query)
        too_large: set[types.Ask] = set()
        cached: dict[types.Ask, types.Probability] = {}
        pending: set[asyncio.Task[AskResult]] = set()
        try:
            for state, queries in by_state.items():
                for batch in self._batches(state, queries, too_large, cached):
                    task = asyncio.create_task(
                        self._batch(_Request.of(self.model, state, batch))
                    )
                    pending.add(task)
            if too_large:
                yield AskResult(frozenset(too_large), TooLarge())
            if cached:
                yield AskResult(frozenset(cached), cached)
            while pending:
                done, pending = await asyncio.wait(
                    pending, return_when=asyncio.FIRST_COMPLETED
                )
                for task in done:
                    yield task.result()
        finally:
            # Only an ask left before its end leaves a request running.
            for task in pending:
                task.cancel()
            # Each leaves its SDK client and the gate before ask() returns.
            await asyncio.gather(*pending, return_exceptions=True)

    async def _batch(self, request: _Request) -> AskResult:
        """The result of asking request."""
        asks = frozenset(
            types.Ask(state=request.state, query=query)
            for query in request.queries.values()
        )
        try:
            answers = await self._ask(request)
        except UserError as e:
            return AskResult(asks, RequestFailed(str(e)))
        return AskResult(asks, {ask: answers[ask.query] for ask in asks})

    async def _ask(
        self, request: _Request
    ) -> dict[types.Query, types.Probability]:
        """jev's answer to each query of request, each also cached."""
        try:
            async with (
                self._gate,
                typesafe_sdk.AsyncTypeSafeClient(
                    api_key=self.api_key.get_secret_value(),
                    base_url=str(self.base_url),
                    model=request.model,
                    timeout=httpx2.Timeout(None)
                    if math.isinf(self.timeout)
                    else self.timeout,
                    # LiteLLM's pass-through fails on zstd request bodies,
                    # which the SDK sends from 1 KiB up.
                    compression=False,
                    retry=_SDK_RETRY,
                ) as client,
            ):
                response = await self._system_one(client, request)
        except typesafe_sdk.TypeSafeError as e:
            raise UserError(str(e)) from e
        answers: dict[types.Query, types.Probability] = {}
        for name, query in request.queries.items():
            if name not in response.answers:
                raise UserError(f'jev did not answer {name}')
            answer = response.answers[name]
            if not isinstance(answer, typesafe_sdk.NoulAnswer):
                raise UserError(
                    f'{name}: jev answered with a {answer.type}, not a noul'
                )
            try:
                probability = _PROBABILITY_VALIDATOR.validate_python(
                    answer.noul
                )
            except pydantic.ValidationError as e:
                raise UserError(
                    f'{name}: jev answered {answer.noul}, not a probability '
                    'from 0 to 1'
                ) from e
            answers[query] = probability
        # Only once every answer is valid, so a failed request caches none.
        if self.cache is not None:
            for query, probability in answers.items():
                self.cache.put(
                    self.base_url,
                    self.model,
                    request.state,
                    query,
                    probability,
                )
        return answers

    async def _system_one(
        self, client: typesafe_sdk.AsyncTypeSafeClient, request: _Request
    ) -> typesafe_sdk.SystemOneResponse:
        """jev's response to request, retried while jev rate limits it, as
        rate_limit_retry permits."""
        policy = self.rate_limit_retry
        waited = 0.0
        attempts = 0
        while True:
            attempts += 1
            try:
                return await client.system_one(
                    state=request.state.model_dump(mode='json'),
                    questions={
                        name: query.to_typesafe()
                        for name, query in request.queries.items()
                    },
                )
            except typesafe_sdk.TypeSafeRateLimitError as e:
                limited = e
            hint = limited.retry_after_ms
            wait = policy.backoff(attempts) if hint is None else hint / 1000
            if attempts > policy.count or waited + wait > policy.budget:
                raise UserError(
                    f'jev rate limited the request; gave up after {attempts} '
                    f'attempts and {waited:.1f} seconds of waits: {limited}'
                ) from limited
            await asyncio.sleep(wait)
            waited += wait
