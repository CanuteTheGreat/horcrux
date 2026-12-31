#!/usr/bin/env bash
# lane: image-pipeline
# why: the net VM, USB VM and audio VM images share one build/sign/refuse/publish pipeline; its scripts, kernel profiles and workflow must stay consistent (and parse)
python3 -I ci/test_image_pipeline.py
python3 -I tools/svcvm/test_package.py
