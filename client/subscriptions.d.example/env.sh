#!/bin/sh
# 示例订阅脚本：env。
# 第一行输出 Key。第二行输出模型，用逗号分隔。
# 部署时复制到 subscriptions.d/env.sh，并执行 chmod 700。
# 脚本必须属于运行客户端用户。组和其他用户不能有权限。
set -eu

printf '%s\n' "${ANTHROPIC_AUTH_TOKEN:-}"
printf '%s\n' "claude-sonnet-4-5,claude-opus-4-5"
