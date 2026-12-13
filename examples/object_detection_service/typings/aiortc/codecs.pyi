# SPDX-License-Identifier: AGPL-3.0-only

from .rtcrtpparameters import (
    RTCRtpCodecCapability,
    RTCRtpCodecParameters,
    RTCRtpHeaderExtensionParameters,
)

CODECS: dict[str, list[RTCRtpCodecParameters]]
HEADER_EXTENSIONS: dict[str, list[RTCRtpHeaderExtensionParameters]]

def is_rtx(codec: RTCRtpCodecCapability | RTCRtpCodecParameters) -> bool: ...
