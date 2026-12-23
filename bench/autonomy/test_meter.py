import unittest

from meter import combine, measure


START = {"type": "turn.started"}


def completed(**changes):
    usage = {"input_tokens": 10, "cached_input_tokens": 4, "output_tokens": 3}
    usage.update(changes)
    return {"type": "turn.completed", "usage": usage}


class MeterTests(unittest.TestCase):
    def assert_unknown(self, record):
        self.assertIs(record["known"], False)
        self.assertIsNone(record["units"])

    def test_lone_completion(self):
        self.assertEqual(
            measure([completed()]),
            dict(input=10, cached=4, output=3, reasoning=0,
                 turns=1, units=214, known=True),
        )

    def test_only_completed_turns_and_no_double_counting(self):
        events = [
            {"type": "thread.started"},
            START,
            {**completed(), "type": "item.completed"},
            completed(reasoning_output_tokens=2),
            START,
            completed(cached_input_tokens=10, reasoning_output_tokens=3),
        ]
        self.assertEqual(
            measure(events),
            dict(input=20, cached=14, output=6, reasoning=5,
                 turns=2, units=374, known=True),
        )

    def test_explicit_zero_is_known(self):
        result = measure([completed(input_tokens=0, cached_input_tokens=0, output_tokens=0)])
        self.assertIs(result["known"], True)
        self.assertEqual(result["units"], 0)

    def test_missing_usage_or_required_counter(self):
        for usage in (None, [], {}, "bad"):
            self.assert_unknown(measure([{"type": "turn.completed", "usage": usage}]))
        self.assert_unknown(measure([{"type": "turn.completed"}]))
        for key in completed()["usage"]:
            event = completed()
            del event["usage"][key]
            self.assert_unknown(measure([event]))

    def test_invalid_counters(self):
        for key in completed(reasoning_output_tokens=1)["usage"]:
            for value in (True, False, -1, 1.0, "1", None, [], {}):
                with self.subTest(key=key, value=value):
                    self.assert_unknown(measure([completed(**{key: value})]))
        self.assert_unknown(measure([completed(cached_input_tokens=11)]))
        self.assert_unknown(measure([completed(reasoning_output_tokens=4)]))

    def test_incomplete_or_failed_stream(self):
        for events in (
            [], [START], [{"type": "thread.started"}],
            [completed(), START], [START, START, completed()],
            [completed(), {"type": "turn.failed"}],
            [{"type": "error"}, completed()],
            [completed(), {"type": "turn.completed"}, completed()],
        ):
            with self.subTest(events=events):
                self.assert_unknown(measure(events))

    def test_retries_count_and_unknown_propagates(self):
        call = measure([completed(reasoning_output_tokens=1)])
        both = combine([call, call])
        self.assertEqual(
            both,
            dict(input=20, cached=8, output=6, reasoning=2,
                 turns=2, units=428, known=True),
        )
        partial = measure([completed(), START])
        aggregate = combine([partial, call])
        self.assert_unknown(aggregate)
        self.assertEqual(aggregate["turns"], 2)
        self.assert_unknown(combine([both, aggregate]))
        self.assert_unknown(combine([measure([]), call]))
