FROM rust:1.100.1-bookworm AS native
WORKDIR /source
COPY . .
RUN cargo build --locked --release -p markkit-cli --no-default-features --features all_formats
FROM python:3.13-slim-bookworm
ARG MARKKIT_REVISION=development
ENV MARKKIT_REVISION=${MARKKIT_REVISION}
WORKDIR /app
COPY services/converter/requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt && useradd --uid 10001 --create-home converter
COPY --from=native /source/target/release/markkit /usr/local/bin/markkit
COPY services/converter/converter.py .
COPY LICENSE NOTICE /usr/share/doc/markkit-converter/
USER 10001
EXPOSE 8090
ENTRYPOINT ["python", "/app/converter.py"]
CMD ["api"]
