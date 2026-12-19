FROM ubuntu:26.04
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends \
    ca-certificates gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
    gstreamer1.0-plugins-bad gstreamer1.0-nice \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY voice-relay-gstreamer libvoice-gst.so ./
ENTRYPOINT ["/app/voice-relay-gstreamer"]
