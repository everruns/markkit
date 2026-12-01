FROM rust:1.100.1-bookworm AS builder
WORKDIR /source
ARG CARGO_BUILD_JOBS=2
COPY . .
RUN --mount=type=cache,id=markkit-converter-registry,target=/usr/local/cargo/registry --mount=type=cache,id=markkit-converter-target,target=/source/target cargo +1.100.1 build --locked --release -p markkit-converter && install target/release/markkit-converter /usr/local/bin/markkit-converter
FROM debian:bookworm-slim
ARG MARKKIT_REVISION=development
ENV MARKKIT_REVISION=${MARKKIT_REVISION}
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/* && useradd --uid 10001 --create-home converter && install -d -o converter -g converter /data
WORKDIR /data
COPY --from=builder /usr/local/bin/markkit-converter /usr/local/bin/markkit-converter
COPY LICENSE NOTICE /usr/share/doc/markkit-converter/
USER 10001
EXPOSE 8090
ENTRYPOINT ["markkit-converter"]
CMD ["api"]
