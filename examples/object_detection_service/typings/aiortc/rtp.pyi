# SPDX-License-Identifier: AGPL-3.0-only

from typing import Any

from aiortc.rtcrtpparameters import RTCRtpParameters

class HeaderExtensions:
    abs_send_time: int | None
    audio_level: Any
    mid: Any
    repaired_rtp_stream_id: Any
    rtp_stream_id: Any
    transmission_offset: int | None
    transport_sequence_number: int | None
    dependency_descriptor: Any
    motion: Any

class HeaderExtensionsMap:
    def __init__(self) -> None: ...
    def configure(self, parameters: RTCRtpParameters) -> None: ...
    def get(self, extension_profile: int, extension_value: bytes) -> HeaderExtensions: ...
    def set(self, values: HeaderExtensions) -> tuple[int, bytes]: ...

class RtpPacket:
    marker: int
    payload_type: int
    sequence_number: int
    timestamp: int
    ssrc: int
    extensions: HeaderExtensions
    payload: bytes
    def __init__(
        self,
        payload_type: int = ...,
        marker: int = ...,
        sequence_number: int = ...,
        timestamp: int = ...,
        ssrc: int = ...,
        payload: bytes = ...,
    ) -> None: ...
    @classmethod
    def parse(cls, data: bytes, extensions_map: HeaderExtensionsMap = ...) -> RtpPacket: ...
    def serialize(self, extensions_map: HeaderExtensionsMap = ...) -> bytes: ...

def pack_header_extensions(extensions: list[tuple[int, bytes]]) -> tuple[int, bytes]: ...
def unpack_header_extensions(
    extension_profile: int, extension_value: bytes
) -> list[tuple[int, bytes]]: ...
def unwrap_rtx(rtx: RtpPacket, payload_type: int, ssrc: int) -> RtpPacket: ...
