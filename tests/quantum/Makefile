CC ?= cc
CFLAGS ?= -O2 -g
CFLAGS += -std=c11 -Wall -Wextra -Wpedantic -Werror -pthread
CPPFLAGS += -Iinclude -Isrc

BUILD_DIR := build
TARGET := $(BUILD_DIR)/stcp-local
SOURCES := src/main.c src/common.c src/server.c src/client.c
OBJECTS := $(SOURCES:src/%.c=$(BUILD_DIR)/%.o)

.PHONY: all clean check
all: $(TARGET)

$(TARGET): $(OBJECTS)
	$(CC) $(CFLAGS) $(OBJECTS) -o $@

$(BUILD_DIR)/%.o: src/%.c include/stcp_test.h src/common.h
	@mkdir -p $(BUILD_DIR)
	$(CC) $(CPPFLAGS) $(CFLAGS) -c $< -o $@

check: $(TARGET)
	$(TARGET) 2>&1 | grep -q '^Usage:'

clean:
	rm -rf $(BUILD_DIR)
