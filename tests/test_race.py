"""Tests for concurrent dry-run model racing (`freefall race`)."""

from __future__ import annotations

import asyncio
import json

from brain_host import as_brain_host
from freefall.cli import main
from freefall.config import Config
from freefall.decide.fake import FakeDecider
from freefall.providers.base import Delta, Provider
from freefall.race import format_table, race_providers
from freefall.types import Frame


class _TimedProvider(Provider):
    def __init__(self, name: str, delay_s: float, text: str, fail: str | None = None):
        self.name = name
        self.delay_s = delay_s
        self.text = text
        self.fail = fail
        self.timing = None

    async def stream(self, messages, images=(), **kwargs):
        await asyncio.sleep(self.delay_s)
        if self.fail:
            raise RuntimeError(self.fail)
        for line in self.text.splitlines(keepends=True):
            yield Delta(text=line, offset=0.0)


def test_race_providers_ranks_fastest_valid_model_first(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    frame = Frame(jpeg=b"\xff\xd8\xff\xd9", width=1280, height=720, t=0.0)
    models = {
        "slow:model": _TimedProvider("slow", 0.08, 'click 100 200\ndone "slow"\n'),
        "fast:model": _TimedProvider("fast", 0.01, 'click 120 220\ndone "fast"\n'),
        "broken:model": _TimedProvider("broken", 0.001, "", fail="api timeout"),
    }
    report = asyncio.run(
        race_providers(
            ["slow:model", "fast:model", "broken:model"],
            frame,
            "click the search box",
            Config(decider="local"),
            decider=FakeDecider(),
            platform="windows",
            provider_factory=lambda spec, _cfg: models[spec],
        )
    )
    assert report.winner == "fast:model"
    assert [e.provider for e in report.entries] == ["fast:model", "slow:model", "broken:model"]
    assert report.entries[0].usable and report.entries[0].commands == ["click 120 220", 'done "fast"']
    assert "api timeout" in (report.entries[2].error or "")
    table = format_table(report)
    assert "WIN" in table and "fast:model" in table and "ERROR" in table


def test_race_cli_runs_with_fake_providers_and_json_output(capsys, monkeypatch):
    from freefall import cli

    fake_frame = Frame(jpeg=b"\xff\xd8\xff\xd9", width=640, height=480, t=0.0)
    monkeypatch.setattr(cli, "_capture_one_frame", lambda cfg: fake_frame)
    rc = main(
        [
            "race",
            "--providers",
            "fake:demo,fake:demo",
            "--decider",
            "local",
            "--text",
            "search for Jev",
            "--json",
        ]
    )
    assert rc == 0
    out = json.loads(capsys.readouterr().out)
    assert out["winner"] == "fake:demo"
    assert len(out["entries"]) == 2
    assert out["warm"] is False
    assert out["entries"][0]["stream_ms"] is not None


def test_hub_control_warm_race(monkeypatch):
    from freefall import cli
    from freefall.server import Hub

    fake_frame = Frame(jpeg=b"\xff\xd8\xff\xd9", width=960, height=540, t=0.0)
    seen_edges: list[int] = []

    def fake_capture(cfg):
        seen_edges.append(cfg.max_edge)
        return fake_frame

    monkeypatch.setattr(cli, "_capture_one_frame", fake_capture)
    hub = Hub(Config(decider="local"))
    result = asyncio.run(
        hub._run_race(
            {
                "action": "race",
                "providers": ["fake:demo"],
                "decider": "local",
                "task": "find search box",
                "max_edge": 960,
                "media_resolution": "medium",
            }
        )
    )
    assert seen_edges == [960]
    assert result["warm"] is True
    assert result["winner"] == "fake:demo"
    assert result["frame_size"] == [960, 540]
