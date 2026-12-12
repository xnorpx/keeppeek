# SPDX-License-Identifier: AGPL-3.0-only

class RtpPacket:
    marker: int
    payload_type: int
    sequence_number: int
    timestamp: int
    ssrc: int
    payload: bytes

def unpack_header_extensions(
    extension_profile: int, extension_value: bytes
) -> list[tuple[int, bytes]]: ...
def unwrap_rtx(rtx: RtpPacket, payload_type: int, ssrc: int) -> RtpPacket: ...
