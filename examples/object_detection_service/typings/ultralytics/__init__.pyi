# SPDX-License-Identifier: AGPL-3.0-only

from collections.abc import Mapping, Sequence
from typing import Any

import numpy as np
import numpy.typing as npt

class Tensor1D:
    def tolist(self) -> list[float]: ...

class Tensor2D:
    def tolist(self) -> list[list[float]]: ...

class Tensor3D:
    def tolist(self) -> list[list[list[float]]]: ...

class Boxes:
    cls: Tensor1D
    conf: Tensor1D
    xyxy: Tensor2D

class OBB:
    cls: Tensor1D
    conf: Tensor1D
    xyxyxyxy: Tensor3D

class Probs:
    top1: int
    top1conf: float

class Keypoints:
    xy: Sequence[Sequence[Sequence[float]]]

class Result:
    boxes: Boxes | None
    obb: OBB | None
    probs: Probs | None
    masks: Any | None
    keypoints: Keypoints | None
    names: Mapping[int, str]

class _BaseUltralyticsModel:
    def __init__(self, model: str, *, task: str | None = None) -> None: ...
    def predict(
        self,
        source: npt.NDArray[np.uint8],
        *,
        conf: float = ...,
        iou: float = ...,
        imgsz: int = ...,
        device: str = ...,
        half: bool = ...,
        max_det: int = ...,
        verbose: bool = ...,
    ) -> Sequence[Result]: ...

class YOLO(_BaseUltralyticsModel): ...

class YOLOWorld(_BaseUltralyticsModel):
    def set_classes(self, classes: list[str]) -> None: ...

class YOLOE(_BaseUltralyticsModel):
    def set_classes(self, classes: list[str]) -> None: ...

class RTDETR(_BaseUltralyticsModel): ...
class NAS(_BaseUltralyticsModel): ...
