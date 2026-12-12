# SPDX-License-Identifier: AGPL-3.0-only

ParametersDict = dict[str, int | str | None]

class RTCRtcpFeedback:
    type: str
    parameter: str | None
    def __init__(self, *, type: str, parameter: str | None = ...) -> None: ...

class RTCRtpCodecCapability:
    mimeType: str

class RTCRtpCodecParameters:
    mimeType: str
    clockRate: int
    channels: int | None
    payloadType: int
    rtcpFeedback: list[RTCRtcpFeedback]
    parameters: ParametersDict
    @property
    def name(self) -> str: ...
    def __init__(
        self,
        *,
        mimeType: str,
        clockRate: int,
        channels: int | None = ...,
        payloadType: int | None = ...,
        rtcpFeedback: list[RTCRtcpFeedback] = ...,
        parameters: ParametersDict = ...,
    ) -> None: ...

class RTCRtpHeaderExtensionParameters:
    id: int
    uri: str
    def __init__(self, *, id: int, uri: str) -> None: ...

class RTCRtpParameters:
    headerExtensions: list[RTCRtpHeaderExtensionParameters]
    def __init__(
        self, *, headerExtensions: list[RTCRtpHeaderExtensionParameters] = ...
    ) -> None: ...
