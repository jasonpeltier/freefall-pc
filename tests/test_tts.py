"""Offline unit tests for Gemini 3.8 Neural TTS and Live voice selection."""

from __future__ import annotations

import asyncio
import base64
import json

import httpx

from freefall.audio.tts import DEFAULT_TTS_MODEL, build_tts_payload, stream_gemini_tts
from freefall.config import Config
from freefall.providers import _http
from freefall.providers.gemini_live import LiveSessionConfig, build_setup_message


def test_build_tts_payload_and_stream_pcm(monkeypatch):
    pcm1 = b"\x01\x00\x02\x00" * 10
    pcm2 = b"\x03\x00\x04\x00" * 10
    events = [
        {"event_type": "interaction.created"},
        {"event_type": "step.delta", "delta": {"type": "audio", "data": base64.b64encode(pcm1).decode("ascii")}},
        {"event_type": "step.delta", "delta": {"type": "audio", "data": base64.b64encode(pcm2).decode("ascii")}},
        {"event_type": "interaction.completed"},
    ]
    seen = []

    def handler(req: httpx.Request) -> httpx.Response:
        seen.append(req)
        body = "".join(f"data: {json.dumps(e)}\n\n" for e in events)
        return httpx.Response(200, content=body.encode(), headers={"content-type": "text/event-stream"})

    c = httpx.AsyncClient(transport=httpx.MockTransport(handler))
    monkeypatch.setattr(_http, "client", lambda base_url="": c)

    async def go():
        return [
            chunk
            async for chunk in stream_gemini_tts(
                "Hello there",
                api_key="test-key",
                voice="Aoede",
                style="warm and concise",
            )
        ]

    chunks = asyncio.run(go())
    assert chunks == [pcm1, pcm2]
    assert seen[0].url.path.endswith("/interactions")
    assert seen[0].headers["x-goog-api-key"] == "test-key"
    req_body = json.loads(seen[0].content)
    assert req_body["model"] == DEFAULT_TTS_MODEL
    assert req_body["stream"] is True
    assert req_body["response_format"] == {"type": "audio"}
    assert req_body["generation_config"]["speech_config"] == [{"voice": "Aoede"}]
    assert req_body["input"][0]["content"][0]["annotations"][0]["style"] == "warm and concise"


def test_gemini_live_setup_includes_voice_name():
    msg = build_setup_message(
        "gemini-4-live",
        LiveSessionConfig(voice_name="Puck"),
    )
    assert msg["setup"]["generationConfig"]["speechConfig"] == {
        "voiceConfig": {"prebuiltVoiceConfig": {"voiceName": "Puck"}}
    }


def test_tts_payload_omits_empty_style():
    p = build_tts_payload("Hi", voice="Kore")
    assert "annotations" not in p["input"][0]["content"][0]
    assert Config().tts_voice == "Kore"
