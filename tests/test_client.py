import asyncio
import unittest
from unittest import mock

import pydantic

from jev_lint import jev
from jev_lint.jev import cache
from tests import base

_STATE = base.TextState(text='print(1)')
_PRINT = jev.Query(
    instructions=jev.Instructions(task='Judge it.', flags='calls to print'),
    criteria=jev.Criteria(true='print(x)', false='log.info(x)'),
)
_EXCEPT = jev.Query(
    instructions=jev.Instructions(
        task='Judge it.', flags='bare except clauses'
    )
)
_ASK_PRINT = jev.Ask(state=_STATE, query=_PRINT)
_ASK_EXCEPT = jev.Ask(state=_STATE, query=_EXCEPT)
# A request names its nouls in the order of their JSON: _EXCEPT is q1 and
# _PRINT is q2.
_ASKS = frozenset({_ASK_PRINT, _ASK_EXCEPT})


def _noul(flags: str) -> jev.Query:
    return jev.Query(
        instructions=jev.Instructions(task='Judge it.', flags=flags)
    )


class ClientTestCase(base.JevMixin, unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        super().setUp()
        # Each wait between attempts, in seconds, without the wait itself.
        self.sleep = self.enterContext(
            mock.patch.object(asyncio, 'sleep', mock.AsyncMock())
        )

    def waits(self) -> list[float]:
        return [call.args[0] for call in self.sleep.await_args_list]

    def _client(
        self,
        timeout: pydantic.PositiveFloat = 10.0,
        answers: cache.Cache | None = None,
        rate_limit_retry: jev.RateLimitRetry | None = None,
    ) -> jev.Client:
        return jev.Client(
            api_key=pydantic.SecretStr('key'),
            base_url=self.base_url,
            timeout=timeout,
            model='jev-test',
            concurrency=2,
            cache=answers,
            rate_limit_retry=rate_limit_retry,
        )

    async def _results(
        self, client: jev.Client, asks: frozenset[jev.Ask] = _ASKS
    ) -> list[jev.AskResult]:
        return [result async for result in client.ask(asks)]

    async def _probabilities(
        self, client: jev.Client, asks: frozenset[jev.Ask] = _ASKS
    ) -> dict[jev.Ask, float]:
        found: dict[jev.Ask, float] = {}
        for result in await self._results(client, asks):
            found |= result.result()
        return found

    async def test_ask(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.9})
        self.assertEqual(
            await self._probabilities(self._client()),
            {_ASK_EXCEPT: 0.1, _ASK_PRINT: 0.9},
        )
        (sent,) = self.jev_requests()
        self.assertEqual(sent.model, 'jev-test')
        self.assertEqual(sent.state, 'print(1)')
        self.assertEqual(
            sent.questions['q2'].criteria,
            base.SentCriteria(true='print(x)', false='log.info(x)'),
        )

    async def test_no_timeout(self) -> None:
        self.stub_jev({'q1': 0.2, 'q2': 0.3})
        found = await self._probabilities(self._client(timeout=float('inf')))
        self.assertEqual(len(found), 2)

    async def test_answers_from_the_cache(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.9})
        with cache.Cache(self.make_dir() / 'cache.sqlite') as answers:
            client = self._client(answers=answers)
            first = await self._probabilities(client)
            second = await self._results(client)
        (cached,) = second
        self.assertEqual(cached.result(), first)
        self.assertEqual(len(self.jev_requests()), 1)

    async def test_asks_too_large_even_alone(self) -> None:
        too_large = jev.Ask(
            state=base.TextState(text='x' * 200_000), query=_PRINT
        )
        (result,) = await self._results(self._client(), frozenset({too_large}))
        self.assertEqual(result.asks, frozenset({too_large}))
        with self.assertRaisesRegex(jev.TooLarge, 'cannot fit'):
            result.result()
        self.assertEqual(self.jev_requests(), [])

    async def test_asks_a_state_in_as_few_requests_as_fit(self) -> None:
        self.stub_jev({'q1': 0.1, 'q2': 0.2})
        # The state and one or two nouls fit jev's context window; the state
        # and all three do not.
        state = base.TextState(text='x' * 40_000)
        asks = frozenset(
            jev.Ask(state=state, query=_noul(letter * 40_000))
            for letter in 'abc'
        )
        found = await self._probabilities(self._client(), asks)
        self.assertEqual(set(found), asks)
        self.assertEqual(
            sorted(len(r.questions) for r in self.jev_requests()), [1, 2]
        )

    async def test_an_answer_that_is_not_a_noul(self) -> None:
        self.stub_jev(
            {
                'q1': {
                    'type': 'choice',
                    'choice': 'a',
                    'confidence': 1.0,
                    'probabilities': {'a': 1.0},
                },
                'q2': 0.1,
            }
        )
        (result,) = await self._results(self._client())
        self.assertEqual(result.asks, _ASKS)
        with self.assertRaisesRegex(jev.RequestFailed, 'q1: .*choice'):
            result.result()

    async def test_an_answer_that_is_not_a_probability(self) -> None:
        self.stub_jev({'q1': 1.5, 'q2': 0.1})
        (result,) = await self._results(self._client())
        with self.assertRaisesRegex(
            jev.RequestFailed, 'q1: .*not a probability'
        ):
            result.result()

    async def test_an_answer_that_is_missing(self) -> None:
        self.stub_jev({'q1': 0.9})
        (result,) = await self._results(self._client())
        with self.assertRaisesRegex(jev.RequestFailed, 'did not answer q2$'):
            result.result()

    async def test_a_failed_request_caches_none_of_its_answers(self) -> None:
        self.stub_jev({'q1': 0.9})
        with cache.Cache(self.make_dir() / 'cache.sqlite') as answers:
            client = self._client(answers=answers)
            await self._results(client)
            (result,) = await self._results(client)
        with self.assertRaises(jev.RequestFailed):
            result.result()
        self.assertEqual(
            [len(r.questions) for r in self.jev_requests()], [2, 2]
        )

    async def test_an_api_error(self) -> None:
        self.stub_jev(status=400, body={'detail': 'bad request'})
        (result,) = await self._results(self._client())
        with self.assertRaises(jev.RequestFailed):
            result.result()

    async def test_retries_a_rate_limit_past_the_sdk_default(self) -> None:
        # The SDK alone gives up after its third attempt.
        self.stub_jev(status=429, body={'detail': 'slow down'}, times=5)
        self.stub_jev({'q1': 0.1, 'q2': 0.9}, priority=9)
        self.assertEqual(
            await self._probabilities(self._client()),
            {_ASK_EXCEPT: 0.1, _ASK_PRINT: 0.9},
        )
        self.assertEqual(len(self.jev_requests()), 6)
        waits = self.waits()
        self.assertEqual(len(waits), 5)
        for retry, wait in enumerate(waits, 1):
            self.assertGreaterEqual(wait, 2.0 ** (retry - 1) / 2)
            self.assertLessEqual(wait, 2.0 ** (retry - 1))

    async def test_waits_as_long_as_retry_after_says(self) -> None:
        self.stub_jev(
            status=429,
            body={'detail': 'slow down'},
            headers={'Retry-After': '120'},
            times=1,
        )
        self.stub_jev(
            status=429,
            body={'detail': 'slow down'},
            headers={'retry-after-ms': '2500'},
            times=1,
        )
        self.stub_jev({'q1': 0.1, 'q2': 0.9}, priority=9)
        found = await self._probabilities(self._client())
        self.assertEqual(len(found), 2)
        self.assertEqual(self.waits(), [120.0, 2.5])

    async def test_gives_up_after_its_retries(self) -> None:
        self.stub_jev(status=429, body={'detail': 'slow down'})
        (result,) = await self._results(self._client())
        with self.assertRaisesRegex(
            jev.RequestFailed,
            r'^jev rate limited the request; gave up after 21 attempts and '
            r'\d+\.\d seconds of waits: .*429 slow down',
        ):
            result.result()
        self.assertEqual(len(self.jev_requests()), 21)
        self.assertEqual(len(self.waits()), 20)

    async def test_gives_up_before_its_waits_pass_the_budget(self) -> None:
        self.stub_jev(
            status=429,
            body={'detail': 'slow down'},
            headers={'Retry-After': '400'},
        )
        (result,) = await self._results(self._client())
        with self.assertRaisesRegex(
            jev.RequestFailed,
            'gave up after 3 attempts and 800.0 seconds of waits',
        ):
            result.result()
        self.assertEqual(self.waits(), [400.0, 400.0])

    async def test_the_rate_limit_retry_is_configurable(self) -> None:
        self.stub_jev(status=429, body={'detail': 'slow down'})
        client = self._client(
            rate_limit_retry=jev.RateLimitRetry(count=1, initial=3.0)
        )
        (result,) = await self._results(client)
        with self.assertRaisesRegex(
            jev.RequestFailed, 'gave up after 2 attempts'
        ):
            result.result()
        (wait,) = self.waits()
        self.assertGreaterEqual(wait, 1.5)
        self.assertLessEqual(wait, 3.0)


class RateLimitRetryTestCase(unittest.TestCase):
    def test_backoff_doubles_up_to_most(self) -> None:
        policy = jev.RateLimitRetry()
        for retry, most in [(1, 1.0), (2, 2.0), (7, 60.0), (1000, 60.0)]:
            wait = policy.backoff(retry)
            self.assertGreaterEqual(wait, most / 2)
            self.assertLessEqual(wait, most)
