# HQ-Bench v1.0 Scorecard — `hq-agent 7.2.0`

- **Score:** **5/5 PASS (100.0%)**
- **Binary:** `/Users/hoangquoc/.agent-command/bin/hq-agent`

| ID | Bài kiểm thử | Kết quả | Thời gian | Tool calls | Chi tiết xác minh |
| :--- | :--- | :---: | ---: | ---: | :--- |
| B1 | Fast-Path Greeting (0 tools) | **PASS** | 2566 ms | 0 | reply="Hello! I'm ready to help. What do you need assistance with today?" |
| B2 | Exact Codebase Inspection | **PASS** | 6724 ms | 1 | found_7.2.0=True, tools=['Read: /Users/hoangquoc/Development/hq_agent/Cargo.toml'] |
| B3 | Autonomous Bugfix + Independent Pytest | **PASS** | 27749 ms | 5 | independent_pytest_rc=0 (.. [100%] 2 passed in 0.00s) |
| B4 | Supreme Fleet Commander (Hub + Windows) | **PASS** | 11023 ms | 2 | used_fleet=True, tools=['Fleet (hub): health', 'Fleet (hub): machines'] |
| B5 | Omni-Command Excel Report via Gateway | **PASS** | 71531 ms | 5 | new_xlsx=bao_cao_doanh_thu_q2_2027_20261231_002956.xlsx (8320B), used_omni=True, tools=['Fleet (hub): omni_run', 'List: /Users/hoangquoc/Development/hq_agent', 'Analyze Project: overview'] |
