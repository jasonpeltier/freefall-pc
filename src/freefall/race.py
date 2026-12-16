"""Concurrent dry-run model arena (`freefall race`).

Feeds the exact same screen frame, optional accessibility element table, and
task concurrently to 2+ planner providers using Freefall's real prompt,
LineParser, and SafetyGate. Never posts any OS input; scores each model on
time-to-first-command, total latency, planned commands, safety verdicts, and
token usage so you can see which model wins on your real screen.
"""

from __future__ import annotations

import asyncio
from dataclasses import asdict, dataclass, field
from time import perf_counter
from typing import Any, Callable, Sequence

from .brain.prompt import build_context, system_prompt
from .commands import Command, LineParser, Rejected, coordinate_space
from .config import Config
from .decide import get_decider
from .decide.base import Decider
from .elements import ElementTable
from .platforms import resolve_platform
from .providers import get_provider
from .providers.base import Message, Provider
from .redact import error_text
from .safety.gate import SafetyGate
from .types import Frame


@dataclass
class RaceEntry:
    provider: str
    ok: bool = False
    headers_ms: float | None = None
    first_cmd_ms: float | None = None
    stream_ms: float | None = None
    total_ms: float = 0.0
    commands: list[str] = field(default_factory=list)
    verdicts: list[dict[str, str]] = field(default_factory=list)
    rejected: list[str] = field(default_factory=list)
    input_tokens: int | None = None
    output_tokens: int | None = None
    cached_tokens: int | None = None
    error: str | None = None

    @property
    def usable(self) -> bool:
        """Has at least one valid, non-blocked command."""
        if not self.ok or not self.commands:
            return False
        return any(v.get("action") != "deny" for v in self.verdicts)


@dataclass
class RaceReport:
    task: str
    platform: str
    frame_size: tuple[int, int]
    entries: list[RaceEntry]
    winner: str | None
    warm: bool = False

    def to_dict(self) -> dict[str, Any]:
        return {
            "task": self.task,
            "platform": self.platform,
            "frame_size": list(self.frame_size),
            "winner": self.winner,
            "warm": self.warm,
            "entries": [asdict(e) for e in self.entries],
        }


async def _run_one(
    spec: str,
    frame: Frame,
    task: str,
    cfg: Config,
    *,
    decider: Decider | None,
    elements: ElementTable | None,
    platform: str,
    gate_platform: str | None,
    timeout_s: float,
    provider_factory: Callable[[str, Config], Provider],
) -> RaceEntry:
    start = perf_counter()
    entry = RaceEntry(provider=spec)
    try:
        provider = provider_factory(spec, cfg)
    except Exception as exc:
        entry.total_ms = round((perf_counter() - start) * 1000, 1)
        entry.error = error_text(exc)
        return entry

    space = coordinate_space(spec)
    sys_msg = system_prompt(
        space=space,
        elements=elements is not None,
        platform=platform,
    )
    ctx_msg = build_context(
        task=task,
        frame=frame,
        turn=1,
        max_turns=cfg.max_turns,
        held="none",
        confirmed=[],
        feedback=[],
        elements=elements.lines(space) if elements else None,
        elements_truncated=bool(elements and elements.truncated),
    )
    messages = [Message("system", sys_msg), Message("user", ctx_msg)]
    parser = LineParser(width=frame.width, height=frame.height, space=space, elements=elements)
    gate = SafetyGate(decider, platform=gate_platform)

    async def stream_and_parse() -> None:
        async for chunk in provider.stream(messages, images=[frame]):
            text = chunk.text if hasattr(chunk, "text") else str(chunk)
            for item in parser.feed(text):
                if isinstance(item, Command):
                    if entry.first_cmd_ms is None:
                        entry.first_cmd_ms = round((perf_counter() - start) * 1000, 1)
                    entry.commands.append(item.raw)
                    verdict = await gate.check(item, frame, task)
                    entry.verdicts.append({"cmd": item.raw, "action": verdict.action, "reason": verdict.reason})
                elif isinstance(item, Rejected):
                    entry.rejected.append(item.reason)
        for item in parser.flush():
            if isinstance(item, Command):
                if entry.first_cmd_ms is None:
                    entry.first_cmd_ms = round((perf_counter() - start) * 1000, 1)
                entry.commands.append(item.raw)
                verdict = await gate.check(item, frame, task)
                entry.verdicts.append({"cmd": item.raw, "action": verdict.action, "reason": verdict.reason})
            elif isinstance(item, Rejected):
                entry.rejected.append(item.reason)

    try:
        async with asyncio.timeout(timeout_s):
            await stream_and_parse()
        entry.ok = True
        timing = getattr(provider, "timing", None)
        if timing is not None:
            entry.input_tokens = getattr(timing, "input_tokens", None)
            entry.output_tokens = getattr(timing, "output_tokens", None)
            entry.cached_tokens = getattr(timing, "cached_tokens", None)
            req_start = getattr(timing, "request_start", None)
            headers_at = getattr(timing, "headers_at", None)
            if isinstance(req_start, (int, float)) and isinstance(headers_at, (int, float)) and headers_at >= req_start:
                entry.headers_ms = round((headers_at - req_start) * 1000, 1)
    except TimeoutError:
        entry.error = f"timed out after {timeout_s:.1f}s"
    except Exception as exc:
        entry.error = error_text(exc)
    finally:
        entry.total_ms = round((perf_counter() - start) * 1000, 1)
        if entry.first_cmd_ms is not None and entry.total_ms >= entry.first_cmd_ms:
            entry.stream_ms = round(entry.total_ms - entry.first_cmd_ms, 1)
    return entry


def _rank_key(entry: RaceEntry) -> tuple[int, float, float]:
    return (
        0 if entry.usable else (1 if entry.ok else 2),
        entry.first_cmd_ms if entry.first_cmd_ms is not None else float("inf"),
        entry.total_ms,
    )


async def race_providers(
    specs: Sequence[str],
    frame: Frame,
    task: str,
    cfg: Config,
    *,
    decider: Decider | None = None,
    elements: ElementTable | None = None,
    platform: str | None = None,
    timeout_s: float = 30.0,
    warm: bool = False,
    provider_factory: Callable[[str, Config], Provider] = get_provider,
) -> RaceReport:
    """Run all `specs` concurrently on the same `frame` and `task` in dry-run."""
    if not specs:
        raise ValueError("at least one provider spec is required")
    plat = resolve_platform(platform)
    resolved_decider = decider if decider is not None else get_decider(cfg.decider, cfg)
    entries = list(
        await asyncio.gather(
            *[
                _run_one(
                    spec,
                    frame,
                    task,
                    cfg,
                    decider=resolved_decider,
                    elements=elements,
                    platform=plat,
                    gate_platform=platform,
                    timeout_s=timeout_s,
                    provider_factory=provider_factory,
                )
                for spec in specs
            ]
        )
    )
    ranked = sorted(entries, key=_rank_key)
    winner = ranked[0].provider if ranked and ranked[0].usable else None
    return RaceReport(
        task=task,
        platform=plat,
        frame_size=(frame.width, frame.height),
        entries=ranked,
        winner=winner,
        warm=warm,
    )


def format_table(report: RaceReport) -> str:
    """Human-readable scoreboard for `freefall race`."""
    lines = [
        f"Freefall Model Race ({report.platform}, frame {report.frame_size[0]}x{report.frame_size[1]})",
        f"Task: {report.task}",
        "",
        f"{'Rank':<5} {'Provider':<38} {'1st cmd':>9} {'Total':>9} {'Status':<10} Plan",
        "-" * 96,
    ]
    for i, e in enumerate(report.entries, 1):
        first = f"{e.first_cmd_ms:.0f} ms" if e.first_cmd_ms is not None else "-"
        total = f"{e.total_ms:.0f} ms"
        if e.error:
            status = "ERROR"
            detail = e.error
        elif e.usable:
            status = "WIN" if e.provider == report.winner else "OK"
            detail = " ; ".join(e.commands)
        else:
            status = "EMPTY"
            detail = "no valid commands"
        lines.append(f"{i:<5} {e.provider:<38} {first:>9} {total:>9} {status:<10} {detail}")
    return "\n".join(lines)
