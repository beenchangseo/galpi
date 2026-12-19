#!/bin/sh
# A program that must not be invoked. It leaves a mark that it was invoked and runs the command it got as is.
echo "$*" >> "$(dirname "$0")/ran"
exec "$@"
