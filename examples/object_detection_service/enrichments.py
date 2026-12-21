# SPDX-License-Identifier: AGPL-3.0-only
"""Pluggable Frigate-parity AI enrichments: classification, face, LPR, audio, GenAI, embeddings."""

from __future__ import annotations

import asyncio
import base64
import logging
import math
import re
from collections.abc import Awaitable, Callable, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime
from pathlib import Path
from typing import Any, Literal

import aiohttp
import numpy as np
import numpy.typing as npt

from yolo_models import ModelSpec, UniversalYoloDetector

LOGGER = logging.getLogger(__name__)
ImageArray = npt.NDArray[np.uint8]

GenAiProvider = Literal["none", "ollama", "openai", "gemini"]
SemanticProvider = Literal["none", "ollama", "openai", "local_histogram"]
GENAI_PROVIDERS: tuple[GenAiProvider, ...] = ("none", "ollama", "openai", "gemini")
SEMANTIC_PROVIDERS: tuple[SemanticProvider, ...] = ("none", "ollama", "openai", "local_histogram")

MAX_ENRICHMENT_TIMEOUT_SECONDS = 30.0
MAX_DESCRIPTION_CHARS = 4_000
MAX_EMBEDDING_DIMENSIONS = 4_096
MAX_KNOWN_FACES = 256
MAX_PLATE_CHARS = 16
PLATE_PATTERN = re.compile(r"[A-Z0-9]{4,10}")


@dataclass(frozen=True)
class ClassifierConfig:
    enabled: bool = False
    model: str = ""
    target_labels: tuple[str, ...] = ("bird", "animal")
    threshold: float = 0.7
    device: str = "auto"

    def __post_init__(self) -> None:
        if not math.isfinite(self.threshold) or not 0.0 <= self.threshold <= 1.0:
            raise ValueError("classifier threshold must be between 0 and 1")


@dataclass(frozen=True)
class FaceConfig:
    enabled: bool = False
    faces_dir: Path | None = None
    detector_model: str = ""
    recognition_threshold: float = 0.72
    min_area: float = 0.002
    endpoint_url: str = ""

    def __post_init__(self) -> None:
        if (
            not math.isfinite(self.recognition_threshold)
            or not 0.0 <= self.recognition_threshold <= 1.0
        ):
            raise ValueError("face recognition_threshold must be between 0 and 1")
        if not math.isfinite(self.min_area) or not 0.0 <= self.min_area <= 1.0:
            raise ValueError("face min_area must be between 0 and 1")


@dataclass(frozen=True)
class LprConfig:
    enabled: bool = False
    plate_model: str = ""
    min_confidence: float = 0.6
    min_plate_length: int = 4
    ocr_endpoint_url: str = ""
    use_genai_ocr: bool = False

    def __post_init__(self) -> None:
        if not math.isfinite(self.min_confidence) or not 0.0 <= self.min_confidence <= 1.0:
            raise ValueError("LPR min_confidence must be between 0 and 1")
        if not 2 <= self.min_plate_length <= MAX_PLATE_CHARS:
            raise ValueError(f"LPR min_plate_length must be between 2 and {MAX_PLATE_CHARS}")


@dataclass(frozen=True)
class GenAiConfig:
    provider: GenAiProvider = "none"
    base_url: str = ""
    model: str = ""
    api_key_env: str = ""
    prompt: str = (
        "Describe the main person, vehicle, animal, or package in this security camera image "
        "in one concise factual sentence."
    )
    activity_context_prompt: str = ""
    timeout_seconds: float = 15.0

    def __post_init__(self) -> None:
        if self.provider not in GENAI_PROVIDERS:
            raise ValueError(f"GenAI provider must be one of {', '.join(GENAI_PROVIDERS)}")
        if (
            not math.isfinite(self.timeout_seconds)
            or not 1.0 <= self.timeout_seconds <= MAX_ENRICHMENT_TIMEOUT_SECONDS
        ):
            raise ValueError(
                f"GenAI timeout must be between 1 and {MAX_ENRICHMENT_TIMEOUT_SECONDS}s"
            )


@dataclass(frozen=True)
class SemanticSearchConfig:
    provider: SemanticProvider = "none"
    base_url: str = ""
    model: str = "nomic-embed-text"
    model_version: str = "1"
    producer_id: str = "keeppeek-ai"
    api_key_env: str = ""
    timeout_seconds: float = 10.0

    def __post_init__(self) -> None:
        if self.provider not in SEMANTIC_PROVIDERS:
            raise ValueError(f"semantic provider must be one of {', '.join(SEMANTIC_PROVIDERS)}")
        if (
            not math.isfinite(self.timeout_seconds)
            or not 1.0 <= self.timeout_seconds <= MAX_ENRICHMENT_TIMEOUT_SECONDS
        ):
            raise ValueError(
                f"semantic timeout must be between 1 and {MAX_ENRICHMENT_TIMEOUT_SECONDS}s"
            )


@dataclass(frozen=True)
class AudioConfig:
    enabled: bool = False
    min_volume_db: float = -32.0
    cooldown_seconds: float = 10.0
    listen_labels: tuple[str, ...] = ("bark", "speech", "scream", "glass", "siren", "alarm")
    transcription_url: str = ""
    transcription_model: str = "whisper-1"
    api_key_env: str = ""

    def __post_init__(self) -> None:
        if not math.isfinite(self.min_volume_db) or not -100.0 <= self.min_volume_db <= 0.0:
            raise ValueError("audio min_volume_db must be between -100 and 0 dBFS")
        if not math.isfinite(self.cooldown_seconds) or self.cooldown_seconds < 0.0:
            raise ValueError("audio cooldown_seconds must not be negative")


@dataclass(frozen=True)
class EnrichmentConfig:
    classifier: ClassifierConfig = field(default_factory=ClassifierConfig)
    face: FaceConfig = field(default_factory=FaceConfig)
    lpr: LprConfig = field(default_factory=LprConfig)
    genai: GenAiConfig = field(default_factory=GenAiConfig)
    semantic: SemanticSearchConfig = field(default_factory=SemanticSearchConfig)
    audio: AudioConfig = field(default_factory=AudioConfig)


@dataclass(frozen=True)
class EnrichmentOutcome:
    sub_label: str | None = None
    sub_label_score: float | None = None
    face_name: str | None = None
    license_plate: str | None = None
    description: str | None = None
    embedding: tuple[float, ...] | None = None
    embedding_model_id: str | None = None
    extra_payload: dict[str, object] = field(default_factory=dict)


@dataclass(frozen=True)
class AudioTrigger:
    timestamp: datetime
    volume_db: float
    confidence: float
    label: str
    transcript: str | None = None


def crop_normalized_box(
    image: ImageArray, box: tuple[float, float, float, float], padding: float = 0.08
) -> ImageArray:
    """Extract a padded RGB crop from normalized [x, y, width, height] coordinates."""
    if image.size == 0 or image.ndim != 3:
        return np.empty((0, 0, 3), dtype=np.uint8)
    height, width = image.shape[0], image.shape[1]
    x, y, bw, bh = box
    px = bw * padding
    py = bh * padding
    x1 = max(0, math.floor((x - px) * width))
    y1 = max(0, math.floor((y - py) * height))
    x2 = min(width, math.ceil((x + bw + px) * width))
    y2 = min(height, math.ceil((y + bh + py) * height))
    if x2 <= x1 or y2 <= y1:
        return np.empty((0, 0, 3), dtype=np.uint8)
    return image[y1:y2, x1:x2].copy()


def _l2_normalize(vector: npt.NDArray[np.float32]) -> npt.NDArray[np.float32] | None:
    norm = float(np.linalg.norm(vector))
    if not math.isfinite(norm) or norm <= 1e-12:
        return None
    return (vector / norm).astype(np.float32)


def compute_local_visual_embedding(image: ImageArray) -> list[float]:
    """Compute a 64-dim normalized RGB+spatial descriptor for local semantic search."""
    if image.size == 0 or image.ndim != 3:
        return []
    # ponytail: Lightweight 64-dim RGB+spatial descriptor avoids bundling CLIP weights in CI;
    # switch semantic.provider to ollama or openai for full CLIP/multimodal text-to-image search.
    h, w, _ = image.shape
    bins = 16
    features: list[float] = []
    for channel in range(3):
        hist, _ = np.histogram(image[:, :, channel], bins=bins, range=(0, 256))
        features.extend(float(v) for v in hist)
    # 4x4 luminance grid captures coarse spatial composition.
    gray = image.mean(axis=2)
    row_edges = np.linspace(0, h, 5, dtype=int)
    col_edges = np.linspace(0, w, 5, dtype=int)
    for r in range(4):
        for c in range(4):
            patch = gray[
                row_edges[r] : max(row_edges[r + 1], row_edges[r] + 1),
                col_edges[c] : max(col_edges[c + 1], col_edges[c] + 1),
            ]
            features.append(float(patch.mean()) / 255.0 if patch.size else 0.0)
    vec = _l2_normalize(np.array(features, dtype=np.float32))
    return vec.tolist() if vec is not None else []


def _face_signature(crop: ImageArray) -> npt.NDArray[np.float32] | None:
    if crop.size == 0 or crop.ndim != 3:
        return None
    import cv2

    gray = cv2.cvtColor(crop, cv2.COLOR_RGB2GRAY)
    resized = cv2.resize(gray, (32, 32), interpolation=cv2.INTER_AREA).astype(np.float32)
    centered = resized - float(resized.mean())
    return _l2_normalize(centered.reshape(-1))


class CropClassifier:
    """Runs an Ultralytics classification model on object crops for bird/custom sub-labels."""

    def __init__(
        self, config: ClassifierConfig, *, detector: UniversalYoloDetector | None = None
    ) -> None:
        self._config = config
        self._targets = {label.casefold() for label in config.target_labels}
        self._detector = detector

    def _ensure_detector(self) -> UniversalYoloDetector | None:
        if not self._config.enabled or not self._config.model:
            return None
        if self._detector is None:
            self._detector = UniversalYoloDetector(
                ModelSpec(model=self._config.model, task="classify", device=self._config.device)
            )
        return self._detector

    def classify(
        self,
        image: ImageArray,
        box: tuple[float, float, float, float],
        raw_label: str,
        event_type: str,
    ) -> tuple[str, float] | None:
        if not self._config.enabled:
            return None
        if (
            self._targets
            and raw_label.casefold() not in self._targets
            and event_type not in self._targets
        ):
            return None
        detector = self._ensure_detector()
        if detector is None:
            return None
        crop = crop_normalized_box(image, box)
        if crop.size == 0:
            return None
        result = detector.classify_crop(crop)
        if result is None or result[1] < self._config.threshold:
            return None
        return result


class FaceRecognizer:
    """Matches cropped person/face regions against a local known-faces gallery."""

    def __init__(self, config: FaceConfig) -> None:
        self._config = config
        self._gallery: list[tuple[str, npt.NDArray[np.float32]]] = []
        if config.enabled and config.faces_dir is not None:
            self._load_gallery(config.faces_dir)

    @property
    def gallery_size(self) -> int:
        return len(self._gallery)

    def _load_gallery(self, faces_dir: Path) -> None:
        if not faces_dir.is_dir():
            LOGGER.warning("known faces directory does not exist: %s", faces_dir)
            return
        import cv2

        loaded = 0
        for person_dir in sorted(faces_dir.iterdir()):
            if not person_dir.is_dir():
                continue
            for image_path in sorted(person_dir.iterdir()):
                if loaded >= MAX_KNOWN_FACES:
                    return
                if image_path.suffix.casefold() not in {".jpg", ".jpeg", ".png", ".webp"}:
                    continue
                bgr = cv2.imread(str(image_path))
                if bgr is None:
                    continue
                rgb = np.asarray(cv2.cvtColor(bgr, cv2.COLOR_BGR2RGB), dtype=np.uint8)
                sig = _face_signature(rgb)
                if sig is not None:
                    self._gallery.append((person_dir.name, sig))
                    loaded += 1

    def recognize(
        self, image: ImageArray, box: tuple[float, float, float, float]
    ) -> tuple[str, float] | None:
        if not self._config.enabled or not self._gallery:
            return None
        _, _, bw, bh = box
        if bw * bh < self._config.min_area:
            return None
        # Focus on upper 45% of a person box where the head typically appears.
        head_box = (box[0], box[1], box[2], box[3] * 0.45)
        crop = crop_normalized_box(image, head_box, padding=0.04)
        sig = _face_signature(crop)
        if sig is None:
            return None
        best_name: str | None = None
        best_score = -1.0
        for name, ref in self._gallery:
            score = float(np.dot(sig, ref))
            if score > best_score:
                best_score = score
                best_name = name
        if best_name is None or best_score < self._config.recognition_threshold:
            return None
        return best_name, min(max(best_score, 0.0), 1.0)


def extract_plate_candidate(text: str, min_length: int = 4) -> str | None:
    """Normalize OCR output and return the first plausible license plate token."""
    cleaned = re.sub(r"[^A-Z0-9\s-]", " ", text.upper())
    compact_tokens = [token.replace("-", "") for token in cleaned.split()]
    for token in compact_tokens:
        if (
            min_length <= len(token) <= MAX_PLATE_CHARS
            and PLATE_PATTERN.fullmatch(token)
            and any(ch.isdigit() for ch in token)
            and any(ch.isalpha() for ch in token)
        ):
            return token
    return None


def _api_key_from_env(env_name: str) -> str | None:
    import os

    if not env_name:
        return None
    value = os.environ.get(env_name, "").strip()
    return value or None


class GenAiDescriber:
    """Async VLM client supporting Ollama, OpenAI-compatible, and Gemini endpoints."""

    def __init__(self, config: GenAiConfig) -> None:
        self._config = config

    @property
    def enabled(self) -> bool:
        return self._config.provider != "none" and bool(self._config.model)

    async def describe(
        self,
        jpeg_bytes: bytes,
        *,
        object_label: str,
        zones: Sequence[str] = (),
        custom_prompt: str | None = None,
    ) -> str | None:
        if not self.enabled or not jpeg_bytes:
            return None
        prompt = custom_prompt or self._build_prompt(object_label, zones)
        b64 = base64.b64encode(jpeg_bytes).decode("ascii")
        timeout = aiohttp.ClientTimeout(total=self._config.timeout_seconds)
        try:
            async with aiohttp.ClientSession(timeout=timeout) as session:
                if self._config.provider == "ollama":
                    text = await self._call_ollama(session, b64, prompt)
                elif self._config.provider == "openai":
                    text = await self._call_openai(session, b64, prompt)
                elif self._config.provider == "gemini":
                    text = await self._call_gemini(session, b64, prompt)
                else:
                    return None
        except (aiohttp.ClientError, TimeoutError, ValueError, KeyError) as error:
            LOGGER.warning("GenAI description failed (%s): %s", self._config.provider, error)
            return None
        cleaned = " ".join((text or "").split()).strip()
        return cleaned[:MAX_DESCRIPTION_CHARS] if cleaned else None

    def _build_prompt(self, object_label: str, zones: Sequence[str]) -> str:
        zone_hint = f" Zones: {', '.join(zones)}." if zones else ""
        context = (
            f" {self._config.activity_context_prompt.strip()}"
            if self._config.activity_context_prompt
            else ""
        )
        return f"{self._config.prompt} Detected: {object_label}.{zone_hint}{context}".strip()

    async def _call_ollama(self, session: aiohttp.ClientSession, b64: str, prompt: str) -> str:
        base = (self._config.base_url or "http://127.0.0.1:11434").rstrip("/")
        payload = {"model": self._config.model, "prompt": prompt, "images": [b64], "stream": False}
        async with session.post(f"{base}/api/generate", json=payload) as resp:
            resp.raise_for_status()
            data: dict[str, Any] = await resp.json()
            return str(data.get("response", ""))

    async def _call_openai(self, session: aiohttp.ClientSession, b64: str, prompt: str) -> str:
        base = (self._config.base_url or "https://api.openai.com/v1").rstrip("/")
        headers = {"Content-Type": "application/json"}
        if api_key := _api_key_from_env(self._config.api_key_env):
            headers["Authorization"] = f"Bearer {api_key}"
        payload = {
            "model": self._config.model,
            "max_tokens": 256,
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": prompt},
                        {
                            "type": "image_url",
                            "image_url": {"url": f"data:image/jpeg;base64,{b64}"},
                        },
                    ],
                }
            ],
        }
        async with session.post(f"{base}/chat/completions", json=payload, headers=headers) as resp:
            resp.raise_for_status()
            data: dict[str, Any] = await resp.json()
            return str(data["choices"][0]["message"]["content"])

    async def _call_gemini(self, session: aiohttp.ClientSession, b64: str, prompt: str) -> str:
        api_key = _api_key_from_env(self._config.api_key_env or "GEMINI_API_KEY")
        if not api_key:
            raise ValueError("Gemini API key environment variable is not set")
        base = (self._config.base_url or "https://generativelanguage.googleapis.com/v1beta").rstrip(
            "/"
        )
        url = f"{base}/models/{self._config.model}:generateContent"
        headers = {"Content-Type": "application/json", "x-goog-api-key": api_key}
        payload = {
            "contents": [
                {
                    "parts": [
                        {"text": prompt},
                        {"inline_data": {"mime_type": "image/jpeg", "data": b64}},
                    ]
                }
            ]
        }
        async with session.post(url, json=payload, headers=headers) as resp:
            resp.raise_for_status()
            data: dict[str, Any] = await resp.json()
            return str(data["candidates"][0]["content"]["parts"][0]["text"])


class SemanticEmbedder:
    """Produces normalized 1..4096-dim vectors for KeepPeek SetEventSearchEmbedding."""

    def __init__(self, config: SemanticSearchConfig) -> None:
        self._config = config

    @property
    def enabled(self) -> bool:
        return self._config.provider != "none"

    @property
    def model_id(self) -> str:
        return self._config.model or self._config.provider

    @property
    def model_version(self) -> str:
        return self._config.model_version

    @property
    def producer_id(self) -> str:
        return self._config.producer_id

    async def embed(self, image: ImageArray, summary_text: str) -> list[float] | None:
        if not self.enabled:
            return None
        if self._config.provider == "local_histogram":
            vec = compute_local_visual_embedding(image)
            return vec or None
        if not summary_text.strip():
            return None
        timeout = aiohttp.ClientTimeout(total=self._config.timeout_seconds)
        try:
            async with aiohttp.ClientSession(timeout=timeout) as session:
                if self._config.provider == "ollama":
                    raw = await self._embed_ollama(session, summary_text)
                elif self._config.provider == "openai":
                    raw = await self._embed_openai(session, summary_text)
                else:
                    return None
        except (aiohttp.ClientError, TimeoutError, ValueError, KeyError) as error:
            LOGGER.warning("semantic embedding failed (%s): %s", self._config.provider, error)
            return None
        if not raw or len(raw) > MAX_EMBEDDING_DIMENSIONS:
            return None
        normalized = _l2_normalize(np.array(raw, dtype=np.float32))
        return normalized.tolist() if normalized is not None else None

    async def _embed_ollama(self, session: aiohttp.ClientSession, text: str) -> list[float]:
        base = (self._config.base_url or "http://127.0.0.1:11434").rstrip("/")
        async with session.post(
            f"{base}/api/embed", json={"model": self._config.model, "input": text}
        ) as resp:
            resp.raise_for_status()
            data: dict[str, Any] = await resp.json()
            embeddings = data.get("embeddings") or []
            return [float(v) for v in (embeddings[0] if embeddings else [])]

    async def _embed_openai(self, session: aiohttp.ClientSession, text: str) -> list[float]:
        base = (self._config.base_url or "https://api.openai.com/v1").rstrip("/")
        headers = {"Content-Type": "application/json"}
        if api_key := _api_key_from_env(self._config.api_key_env):
            headers["Authorization"] = f"Bearer {api_key}"
        async with session.post(
            f"{base}/embeddings",
            json={"model": self._config.model, "input": text},
            headers=headers,
        ) as resp:
            resp.raise_for_status()
            data: dict[str, Any] = await resp.json()
            return [float(v) for v in data["data"][0]["embedding"]]


class AudioEventMonitor:
    """Monitors PCM audio levels and triggers KeepPeek sound events with cooldown."""

    def __init__(self, config: AudioConfig) -> None:
        self._config = config
        self._last_trigger: datetime | None = None

    def evaluate_pcm_s16(
        self, pcm_bytes: bytes, timestamp: datetime | None = None
    ) -> AudioTrigger | None:
        if not self._config.enabled or len(pcm_bytes) < 2:
            return None
        even_len = len(pcm_bytes) - (len(pcm_bytes) % 2)
        samples = np.frombuffer(pcm_bytes[:even_len], dtype=np.int16).astype(np.float32) / 32768.0
        if samples.size == 0:
            return None
        rms = float(np.sqrt(np.mean(samples * samples)))
        db = 20.0 * math.log10(max(rms, 1e-9))
        if db < self._config.min_volume_db:
            return None
        now = timestamp or datetime.now(UTC)
        if (
            self._last_trigger is not None
            and (now - self._last_trigger).total_seconds() < self._config.cooldown_seconds
        ):
            return None
        self._last_trigger = now
        span = max(abs(self._config.min_volume_db), 1.0)
        confidence = min(max((db - self._config.min_volume_db) / span + 0.5, 0.5), 1.0)
        label = self._config.listen_labels[0] if self._config.listen_labels else "sound"
        return AudioTrigger(
            timestamp=now, volume_db=round(db, 2), confidence=round(confidence, 3), label=label
        )


class EnrichmentEngine:
    """Coordinates bounded secondary classification, face, LPR, GenAI, and semantic embeddings."""

    def __init__(
        self,
        config: EnrichmentConfig,
        *,
        classifier: CropClassifier | None = None,
        face: FaceRecognizer | None = None,
        genai: GenAiDescriber | None = None,
        semantic: SemanticEmbedder | None = None,
    ) -> None:
        self._config = config
        self._classifier = classifier or CropClassifier(config.classifier)
        self._face = face or FaceRecognizer(config.face)
        self._genai = genai or GenAiDescriber(config.genai)
        self._semantic = semantic or SemanticEmbedder(config.semantic)
        self._semaphore = asyncio.Semaphore(2)

    async def enrich(
        self,
        *,
        image: ImageArray,
        jpeg_bytes: bytes | None,
        box: tuple[float, float, float, float],
        event_type: str,
        raw_label: str,
        zones: Sequence[str] = (),
        encode_crop_jpeg: Callable[[ImageArray], Awaitable[bytes]] | None = None,
    ) -> EnrichmentOutcome:
        async with self._semaphore:
            sub_label: str | None = None
            sub_score: float | None = None
            face_name: str | None = None
            plate: str | None = None
            description: str | None = None
            extra: dict[str, object] = {}

            cls_result = await asyncio.to_thread(
                self._classifier.classify, image, box, raw_label, event_type
            )
            if cls_result is not None:
                sub_label, sub_score = cls_result
                extra["classification"] = sub_label

            if event_type == "person" and self._config.face.enabled:
                face_result = await asyncio.to_thread(self._face.recognize, image, box)
                if face_result is not None:
                    face_name, face_score = face_result
                    sub_label = face_name
                    sub_score = face_score
                    extra["face_name"] = face_name

            if (
                event_type == "vehicle"
                and self._config.lpr.enabled
                and self._config.lpr.use_genai_ocr
            ):
                crop = crop_normalized_box(image, box, padding=0.05)
                if crop.size > 0 and encode_crop_jpeg is not None and self._genai.enabled:
                    crop_jpeg = await encode_crop_jpeg(crop)
                    ocr_text = await self._genai.describe(
                        crop_jpeg,
                        object_label="license plate",
                        custom_prompt=(
                            "Read the vehicle license plate text only. "
                            "Reply with the plate characters or NONE."
                        ),
                    )
                    if ocr_text:
                        plate = extract_plate_candidate(ocr_text, self._config.lpr.min_plate_length)
                        if plate is not None:
                            sub_label = plate
                            extra["license_plate"] = plate

            if jpeg_bytes and self._genai.enabled:
                description = await self._genai.describe(
                    jpeg_bytes, object_label=sub_label or raw_label or event_type, zones=zones
                )

            summary = " ".join(
                part
                for part in (
                    event_type,
                    raw_label,
                    sub_label or "",
                    " ".join(zones),
                    description or "",
                )
                if part
            )
            embedding = await self._semantic.embed(image, summary)
            return EnrichmentOutcome(
                sub_label=sub_label,
                sub_label_score=sub_score,
                face_name=face_name,
                license_plate=plate,
                description=description,
                embedding=tuple(embedding) if embedding is not None else None,
                embedding_model_id=self._semantic.model_id if embedding is not None else None,
                extra_payload=extra,
            )
