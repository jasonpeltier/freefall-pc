"""Streaming neural text-to-speech via Gemini 3.8 TTS (24 kHz mono PCM16 LE).

Uses the Interactions API (`POST /v1beta/interactions` with `stream: true`),
which emits headerless raw 24 kHz mono 16-bit little-endian PCM chunks
(`audio/l16`) matching Freefall's native WASAPI/CoreAudio playback format.
"""

from __future__ import annotations

import base64
from typing import Any, AsyncIterator

from ..providers._http import sse_json
from ..providers.base import ProviderError

DEFAULT_TTS_MODEL = "gemini-3.8-flash-lite-tts"
DEFAULT_TTS_VOICE = "Kore"
DEFAULT_GEMINI_BASE_URL = "https://generativelanguage.googleapis.com/v1beta"

GEMINI_VOICES: tuple[str, ...] = (
    "Kore",
    "Puck",
    "Aoede",
    "Zephyr",
    "Charon",
    "Fenrir",
    "Leda",
    "Orus",
)


def build_tts_payload(
    text: str,
    *,
    voice: str = DEFAULT_TTS_VOICE,
    model: str = DEFAULT_TTS_MODEL,
    style: str = "",
    stream: bool = True,
) -> dict[str, Any]:
    """Build a Gemini 3.8 TTS Interactions API request payload."""
    content_item: dict[str, Any] = {"type": "text", "text": text}
    if style.strip():
        content_item["annotations"] = [
            {
                "type": "speech_metadata",
                "style": style.strip(),
            }
        ]
    return {
        "model": model.removeprefix("models/"),
        "input": [{"type": "user_input", "content": [content_item]}],
        "response_format": {"type": "audio"},
        "generation_config": {
            "speech_config": [{"voice": voice or DEFAULT_TTS_VOICE}],
        },
        "stream": stream,
    }


async def stream_gemini_tts(
    text: str,
    *,
    api_key: str | None,
    voice: str = DEFAULT_TTS_VOICE,
    model: str = DEFAULT_TTS_MODEL,
    base_url: str = DEFAULT_GEMINI_BASE_URL,
    style: str = "",
) -> AsyncIterator[bytes]:
    """Stream raw 24 kHz mono PCM16 LE audio chunks for `text`."""
    cleaned = text.strip()
    if not cleaned:
        return
    if not api_key:
        raise ProviderError("no Gemini API key (set GEMINI_API_KEY)")
    root = (base_url or DEFAULT_GEMINI_BASE_URL).rstrip("/")
    url = f"{root}/interactions"
    headers = {
        "x-goog-api-key": api_key,
        "content-type": "application/json",
    }
    payload = build_tts_payload(
        cleaned[:2000],
        voice=voice or DEFAULT_TTS_VOICE,
        model=model or DEFAULT_TTS_MODEL,
        style=style,
        stream=True,
    )
    async for ev in sse_json(url, headers=headers, payload=payload, base_url=root):
        ev_type = ev.get("event_type") or ev.get("type")
        if ev_type == "step.delta":
            delta = ev.get("delta")
            if isinstance(delta, dict) and delta.get("type") == "audio":
                data = delta.get("data")
                if isinstance(data, str) and data:
                    yield base64.b64decode(data)
        elif ev_type == "error" or "error" in ev:
            err = ev.get("error")
            msg = err.get("message") if isinstance(err, dict) else str(err or "unknown error")
            raise ProviderError(f"Gemini TTS error: {msg[:200]}")
