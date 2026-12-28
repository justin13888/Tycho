FROM docker.io/library/rust:1.100.1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# Build the dependencies on their own, so that they are cached.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
 && cargo build --release --locked && rm -r src
COPY src src
COPY docs docs
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM scratch
COPY --from=build /src/target/release/tycho /tycho
USER 65532:65532
ENV TYCHO_DATA=/data
EXPOSE 8080 9090
ENTRYPOINT ["/tycho"]
CMD ["serve"]
