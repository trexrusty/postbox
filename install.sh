#!/bin/sh
# Install Postbox, or update it.
#
#   curl -fsSL https://raw.githubusercontent.com/trexrusty/postbox/main/install.sh | sh
#
# It asks whether to run in Docker or as a program. To answer up front, or without a terminal:
#
#   ... | sh -s -- --docker
#   ... | sh -s -- --program
set -eu

version=v0.2.0
repository=https://github.com/trexrusty/postbox
image="ghcr.io/trexrusty/postbox:${version#v}"

fail() {
    echo "$1" >&2
    exit 1
}

has() {
    command -v "$1" >/dev/null 2>&1
}

# The script itself may be on stdin, so questions go to the terminal.
ask() {
    if ! (: </dev/tty) 2>/dev/null; then
        fail "There's no terminal to ask in. Pass --docker or --program."
    fi
    {
        echo "How would you like to run Postbox?"
        echo "  1) In a Docker container that starts with Docker"
        echo "  2) As a program you start with \`postbox\`"
        printf "Choose 1 or 2: "
    } >/dev/tty
    read -r answer </dev/tty || answer=
    case "$answer" in
        1) method=docker ;;
        2) method=program ;;
        *) fail "Nothing was installed. Run it again and choose 1 or 2." ;;
    esac
}

install_docker() {
    has docker || fail "Docker isn't installed: https://docs.docker.com/get-docker/"
    docker info >/dev/null 2>&1 || fail "Docker isn't running, or you don't have permission to use it."

    if ! docker image inspect "$image" >/dev/null 2>&1 && ! docker pull "$image"; then
        echo "Couldn't download Postbox, so it's being built here instead. This takes a few minutes."
        docker build -t "$image" "$repository.git#$version"
    fi

    # Replace only a container this script made. The emails are in a volume, so they're kept.
    if docker container inspect postbox >/dev/null 2>&1; then
        owner=$(docker container inspect -f '{{index .Config.Labels "postbox.installer"}}' postbox)
        [ "$owner" = yes ] || fail "Another container is already called \`postbox\`. Rename or remove it first."
        docker rm -f postbox >/dev/null
    fi
    docker run -d --name postbox --label postbox.installer=yes --restart unless-stopped \
        --add-host host.docker.internal:host-gateway \
        -p "127.0.0.1:${POSTBOX_PORT:-8026}:8026" -v postbox-data:/data "$image" >/dev/null

    echo "Postbox is running at http://localhost:${POSTBOX_PORT:-8026}"
    echo "Remove it with: docker rm -f postbox"
}

install_program() {
    if ! has cargo && [ -x "$HOME/.cargo/bin/cargo" ]; then
        PATH="$PATH:$HOME/.cargo/bin"
    fi
    has cargo || fail "Rust isn't installed. Get it from https://rustup.rs, or pass --docker."
    has cc || has gcc || has clang || fail "A C compiler is needed, such as Debian's \`build-essential\`. Or pass --docker."

    echo "Building Postbox. This takes a few minutes."
    cargo install --locked --force --git "$repository" --tag "$version"

    echo "Start it with: postbox"
}

# Runs last, so a download that stops halfway does nothing.
main() {
    case "${1:-}" in
        --docker) method=docker ;;
        --program) method=program ;;
        "") ask ;;
        *) fail "usage: install.sh [--docker | --program]" ;;
    esac
    "install_$method"
}

main "$@"
