use crate::browser::BrowserManager;
use crate::config::{state_dir, HqAgentConfig};
use crate::tools::truncate_chars;
use chrono::Utc;
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

#[derive(Debug, Clone)]
struct StylePreset {
    id: &'static str,
    name: &'static str,
    category: &'static str,
    keywords: &'static [&'static str],
    atmosphere: &'static str,
    display_font: &'static str,
    body_font: &'static str,
    mono_font: &'static str,
    // Light mode palette
    bg_light: &'static str,
    surface_light: &'static str,
    text_light: &'static str,
    muted_light: &'static str,
    border_light: &'static str,
    // Dark mode palette
    bg_dark: &'static str,
    surface_dark: &'static str,
    text_dark: &'static str,
    muted_dark: &'static str,
    border_dark: &'static str,
    // Brand & semantic colors
    primary: &'static str,
    on_primary: &'static str,
    secondary: &'static str,
    accent: &'static str,
    success: &'static str,
    warning: &'static str,
    danger: &'static str,
    // Geometry & elevation
    radius_sm: &'static str,
    radius_md: &'static str,
    radius_lg: &'static str,
    shadow_card: &'static str,
    motion_curve: &'static str,
    preferred_mode: &'static str, // "light" | "dark" | "adaptive"
    anti_patterns: &'static [&'static str],
}

const STYLE_PRESETS: &[StylePreset] = &[
    StylePreset {
        id: "apple-liquid-glass",
        name: "Apple Liquid Glass (HIG iOS 26 / macOS Tahoe)",
        category: "Mobile & Desktop Native",
        keywords: &["apple", "ios", "macos", "swiftui", "liquid glass", "hig", "glass", "iphone", "ipad"],
        atmosphere: "Translucent layered glass clarity, generous breathing room, crisp semantic hierarchy, tactile spring motion, zero visual clutter.",
        display_font: "SF Pro Display, -apple-system, BlinkMacSystemFont, Inter, sans-serif",
        body_font: "SF Pro Text, -apple-system, BlinkMacSystemFont, Inter, sans-serif",
        mono_font: "SF Mono, ui-monospace, JetBrains Mono, monospace",
        bg_light: "#F5F5F7",
        surface_light: "#FFFFFF",
        text_light: "#1D1D1F",
        muted_light: "#515154",
        border_light: "#D2D2D7",
        bg_dark: "#000000",
        surface_dark: "#1C1C1E",
        text_dark: "#F5F5F7",
        muted_dark: "#A1A1A6",
        border_dark: "#38383A",
        primary: "#0071E3",
        on_primary: "#FFFFFF",
        secondary: "#5E5CE6",
        accent: "#30D158",
        success: "#1F8B4C",
        warning: "#C97A00",
        danger: "#D92D20",
        radius_sm: "10px",
        radius_md: "16px",
        radius_lg: "24px",
        shadow_card: "0 8px 32px rgba(0, 0, 0, 0.08)",
        motion_curve: "cubic-bezier(0.22, 1, 0.36, 1)",
        preferred_mode: "adaptive",
        anti_patterns: &[
            "Heavy opaque drop shadows or thick 2px+ borders around cards",
            "Touch targets smaller than 44x44pt on mobile",
            "Ignoring Dynamic Island / Home Indicator safe areas",
        ],
    },
    StylePreset {
        id: "linear-precision",
        name: "Linear Dark Precision (DevTools & Modern SaaS)",
        category: "SaaS & Developer Tools",
        keywords: &["linear", "saas", "dashboard", "devtools", "developer", "engineering", "dark", "b2b", "workspace", "issue", "project"],
        atmosphere: "Razor-sharp dark obsidian precision, hairline 1px borders, ultra-legible keyboard-first UI, restrained luminous accents.",
        display_font: "Inter, Geist, system-ui, sans-serif",
        body_font: "Inter, Geist, system-ui, sans-serif",
        mono_font: "JetBrains Mono, Geist Mono, ui-monospace, monospace",
        bg_light: "#FAFAFB",
        surface_light: "#FFFFFF",
        text_light: "#111318",
        muted_light: "#525866",
        border_light: "#E2E4E9",
        bg_dark: "#0B0C0E",
        surface_dark: "#14161A",
        text_dark: "#F4F5F8",
        muted_dark: "#9BA1B0",
        border_dark: "#262932",
        primary: "#5E6AD2",
        on_primary: "#FFFFFF",
        secondary: "#38BDF8",
        accent: "#26B5CE",
        success: "#22C55E",
        warning: "#EAB308",
        danger: "#EF4444",
        radius_sm: "6px",
        radius_md: "10px",
        radius_lg: "14px",
        shadow_card: "0 1px 0 rgba(255,255,255,0.05) inset, 0 12px 32px rgba(0,0,0,0.45)",
        motion_curve: "cubic-bezier(0.16, 1, 0.3, 1)",
        preferred_mode: "dark",
        anti_patterns: &[
            "Neon rainbow glow gradients everywhere",
            "Overly rounded 28px pill cards in dense data tables",
            "Low-contrast muted grey text below 4.5:1 on dark surfaces",
        ],
    },
    StylePreset {
        id: "stripe-fintech",
        name: "Stripe Editorial Fintech (Payments & Banking)",
        category: "Fintech & Finance",
        keywords: &["stripe", "fintech", "finance", "bank", "banking", "payment", "wallet", "tài chính", "ngân hàng", "thanh toán", "ví"],
        atmosphere: "Authoritative clarity, deep ink navy typography, crisp tabular numbers, subtle mesh accents, high-trust financial calmness.",
        display_font: "Plus Jakarta Sans, Inter, sans-serif",
        body_font: "Inter, Plus Jakarta Sans, sans-serif",
        mono_font: "JetBrains Mono, tabular-nums, monospace",
        bg_light: "#F6F9FC",
        surface_light: "#FFFFFF",
        text_light: "#0A2540",
        muted_light: "#425466",
        border_light: "#DCE3EC",
        bg_dark: "#071426",
        surface_dark: "#0E213B",
        text_dark: "#F0F6FC",
        muted_dark: "#9BB0C9",
        border_dark: "#1F3656",
        primary: "#4F46E5",
        on_primary: "#FFFFFF",
        secondary: "#0A2540",
        accent: "#00A67E",
        success: "#0E8A5F",
        warning: "#B45309",
        danger: "#DC2626",
        radius_sm: "6px",
        radius_md: "10px",
        radius_lg: "16px",
        shadow_card: "0 6px 24px rgba(10, 37, 64, 0.08)",
        motion_curve: "cubic-bezier(0.2, 0.8, 0.2, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Non-tabular numerals in currency balances or KPI tables",
            "Playful cartoon colors in transaction confirmation screens",
            "Ambiguous destructive vs primary CTA hierarchy",
        ],
    },
    StylePreset {
        id: "vercel-monochrome",
        name: "Vercel Swiss Monochrome (AI & Cloud Infrastructure)",
        category: "Developer & AI Platform",
        keywords: &["vercel", "cloud", "infra", "minimal", "monochrome", "black", "white", "swiss", "nextjs", "cli", "docs"],
        atmosphere: "Ultra-crisp Swiss architectural grid, dramatic pure black & paper white contrast, surgical typography, zero ornamental fluff.",
        display_font: "Geist, Inter, sans-serif",
        body_font: "Geist, Inter, sans-serif",
        mono_font: "Geist Mono, JetBrains Mono, monospace",
        bg_light: "#FFFFFF",
        surface_light: "#FAFAFA",
        text_light: "#0A0A0A",
        muted_light: "#525252",
        border_light: "#E5E5E5",
        bg_dark: "#000000",
        surface_dark: "#111111",
        text_dark: "#FAFAFA",
        muted_dark: "#A3A3A3",
        border_dark: "#262626",
        primary: "#171717",
        on_primary: "#FFFFFF",
        secondary: "#0070F3",
        accent: "#0070F3",
        success: "#16A34A",
        warning: "#CA8A04",
        danger: "#DC2626",
        radius_sm: "6px",
        radius_md: "8px",
        radius_lg: "12px",
        shadow_card: "0 2px 10px rgba(0, 0, 0, 0.05)",
        motion_curve: "cubic-bezier(0.25, 1, 0.5, 1)",
        preferred_mode: "adaptive",
        anti_patterns: &[
            "Generic purple-blue AI gradients",
            "Multi-color decorative icons competing with content",
            "Inconsistent spacing outside the 4px/8px grid",
        ],
    },
    StylePreset {
        id: "airbnb-editorial",
        name: "Airbnb Warm Editorial (Marketplace & Travel)",
        category: "Consumer Marketplace",
        keywords: &["airbnb", "travel", "booking", "hotel", "marketplace", "du lịch", "đặt phòng", "listing", "lifestyle"],
        atmosphere: "Warm human hospitality, full-bleed high-craft photography, effortless scannable cards, joyful coral signature accent.",
        display_font: "Plus Jakarta Sans, DM Sans, sans-serif",
        body_font: "Plus Jakarta Sans, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#FFFFFF",
        surface_light: "#F7F7F7",
        text_light: "#222222",
        muted_light: "#595959",
        border_light: "#DDDDDD",
        bg_dark: "#121212",
        surface_dark: "#1E1E1E",
        text_dark: "#F7F7F7",
        muted_dark: "#B0B0B0",
        border_dark: "#333333",
        primary: "#D90B38",
        on_primary: "#FFFFFF",
        secondary: "#222222",
        accent: "#008489",
        success: "#15803D",
        warning: "#B45309",
        danger: "#C81E1E",
        radius_sm: "8px",
        radius_md: "12px",
        radius_lg: "20px",
        shadow_card: "0 6px 20px rgba(0, 0, 0, 0.08)",
        motion_curve: "cubic-bezier(0.2, 0, 0, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Cramped card metadata with more than 4 text lines",
            "Cropping photography without explicit aspect-ratio lock",
            "Tiny filter pills difficult to tap on mobile",
        ],
    },
    StylePreset {
        id: "notion-minimal",
        name: "Notion Calm Paper (Productivity & Knowledge)",
        category: "Productivity & Notes",
        keywords: &["notion", "notes", "productivity", "wiki", "document", "ghi chú", "quản lý", "calm", "paper", "editorial"],
        atmosphere: "Quiet editorial paper warmth, content-first spacious layout, gentle stone borders, frictionless reading & writing.",
        display_font: "Newsreader, Georgia, serif",
        body_font: "Inter, Be Vietnam Pro, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#FAF9F6",
        surface_light: "#FFFFFF",
        text_light: "#1F1E1C",
        muted_light: "#5C5953",
        border_light: "#E6E2DA",
        bg_dark: "#191918",
        surface_dark: "#232321",
        text_dark: "#ECEBE6",
        muted_dark: "#A6A39B",
        border_dark: "#343330",
        primary: "#2F2E2B",
        on_primary: "#FFFFFF",
        secondary: "#2383E2",
        accent: "#D97706",
        success: "#1E7F5C",
        warning: "#B45309",
        danger: "#C9372C",
        radius_sm: "4px",
        radius_md: "8px",
        radius_lg: "12px",
        shadow_card: "0 1px 3px rgba(31, 30, 28, 0.06)",
        motion_curve: "cubic-bezier(0.2, 0, 0, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Heavy saturated navigation bars competing with document prose",
            "Line lengths exceeding 75 characters in reading columns",
        ],
    },
    StylePreset {
        id: "luxury-ecommerce",
        name: "Atelier Luxury Editorial (Fashion & Premium Commerce)",
        category: "Luxury & E-Commerce",
        keywords: &["luxury", "fashion", "ecommerce", "shop", "store", "boutique", "thời trang", "bán hàng", "cao cấp", "mỹ phẩm", "jewelry", "spa"],
        atmosphere: "Museum-grade editorial luxury, dramatic serif display headlines, generous ivory negative space, obsidian & champagne gold restraint.",
        display_font: "Playfair Display, Cormorant Garamond, serif",
        body_font: "DM Sans, Be Vietnam Pro, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#FBF9F5",
        surface_light: "#FFFFFF",
        text_light: "#141413",
        muted_light: "#57534E",
        border_light: "#E7E2D8",
        bg_dark: "#0E0D0C",
        surface_dark: "#191715",
        text_dark: "#F5F1E8",
        muted_dark: "#B5ACA0",
        border_dark: "#2E2A25",
        primary: "#141413",
        on_primary: "#FBF9F5",
        secondary: "#8A6B2F",
        accent: "#9F7B34",
        success: "#166534",
        warning: "#A16207",
        danger: "#991B1B",
        radius_sm: "2px",
        radius_md: "4px",
        radius_lg: "8px",
        shadow_card: "0 10px 30px rgba(20, 20, 19, 0.06)",
        motion_curve: "cubic-bezier(0.22, 1, 0.36, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Loud red discount badges cluttering product imagery",
            "Bubbly 24px border radii that cheapen luxury craftsmanship",
        ],
    },
    StylePreset {
        id: "healthcare-trust",
        name: "Clinical Calm Trust (Healthcare & Wellness)",
        category: "Healthcare & MedTech",
        keywords: &["health", "healthcare", "medical", "clinic", "hospital", "wellness", "y tế", "bệnh viện", "sức khỏe", "phòng khám"],
        atmosphere: "Serene clinical clarity, accessible large typography, reassuring deep teal trust palette, effortless patient comprehension.",
        display_font: "Lexend, Be Vietnam Pro, sans-serif",
        body_font: "Source Sans 3, Be Vietnam Pro, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F4F9F9",
        surface_light: "#FFFFFF",
        text_light: "#0F292E",
        muted_light: "#415E63",
        border_light: "#D1E3E5",
        bg_dark: "#081C1F",
        surface_dark: "#102A2F",
        text_dark: "#ECFEFF",
        muted_dark: "#99BDC2",
        border_dark: "#1F444B",
        primary: "#0F766E",
        on_primary: "#FFFFFF",
        secondary: "#0369A1",
        accent: "#15803D",
        success: "#15803D",
        warning: "#B45309",
        danger: "#B91C1C",
        radius_sm: "8px",
        radius_md: "12px",
        radius_lg: "18px",
        shadow_card: "0 4px 18px rgba(15, 41, 46, 0.06)",
        motion_curve: "cubic-bezier(0.2, 0.8, 0.2, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Low-contrast pastel text on white backgrounds",
            "Body text smaller than 16px for patient-facing screens",
        ],
    },
    StylePreset {
        id: "edtech-friendly",
        name: "Bright Studio Learning (EdTech & Courses)",
        category: "Education & EdTech",
        keywords: &["edtech", "education", "course", "learning", "school", "giáo dục", "học tập", "khóa học", "lớp học", "quiz"],
        atmosphere: "Encouraging crisp brightness, approachable geometric typography, clear progress milestones, joyful yet focused visual rhythm.",
        display_font: "Outfit, Be Vietnam Pro, sans-serif",
        body_font: "Be Vietnam Pro, Plus Jakarta Sans, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F8FAFC",
        surface_light: "#FFFFFF",
        text_light: "#0F172A",
        muted_light: "#475569",
        border_light: "#E2E8F0",
        bg_dark: "#0B1120",
        surface_dark: "#151F32",
        text_dark: "#F1F5F9",
        muted_dark: "#94A3B8",
        border_dark: "#26344C",
        primary: "#4338CA",
        on_primary: "#FFFFFF",
        secondary: "#0284C7",
        accent: "#D97706",
        success: "#15803D",
        warning: "#B45309",
        danger: "#DC2626",
        radius_sm: "8px",
        radius_md: "14px",
        radius_lg: "20px",
        shadow_card: "0 8px 24px rgba(15, 23, 42, 0.06)",
        motion_curve: "cubic-bezier(0.34, 1.56, 0.64, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Cluttered gamification badges overpowering the core lesson",
            "Unstructured dense paragraphs without progress indicators",
        ],
    },
    StylePreset {
        id: "ai-studio-cyber",
        name: "Obsidian AI Studio (Creative AI & Agentic Platforms)",
        category: "AI & Creative Tools",
        keywords: &["ai", "agent", "llm", "cyber", "studio", "bot", "automation", "trí tuệ nhân tạo", "copilot", "futuristic", "tech"],
        atmosphere: "Tactile graphite studio depth, architectural bento grids, electric cyan telemetry highlights, zero cheap purple-slop clichés.",
        display_font: "Space Grotesk, Be Vietnam Pro, sans-serif",
        body_font: "Inter, Be Vietnam Pro, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F4F6F8",
        surface_light: "#FFFFFF",
        text_light: "#0C1116",
        muted_light: "#4B5563",
        border_light: "#DCE1E7",
        bg_dark: "#090B0E",
        surface_dark: "#12161C",
        text_dark: "#F3F6FA",
        muted_dark: "#94A3B8",
        border_dark: "#232A35",
        primary: "#0E7490",
        on_primary: "#FFFFFF",
        secondary: "#059669",
        accent: "#22D3EE",
        success: "#10B981",
        warning: "#F59E0B",
        danger: "#EF4444",
        radius_sm: "6px",
        radius_md: "12px",
        radius_lg: "18px",
        shadow_card: "0 12px 40px rgba(0, 0, 0, 0.42)",
        motion_curve: "cubic-bezier(0.16, 1, 0.3, 1)",
        preferred_mode: "dark",
        anti_patterns: &[
            "Cliché purple-to-pink glowing hero backgrounds (#667eea -> #764ba2)",
            "Sparkle emoji spam on every heading and button",
        ],
    },
    StylePreset {
        id: "food-hospitality",
        name: "Artisan Culinary Warmth (F&B, Coffee & Restaurant)",
        category: "Food & Hospitality",
        keywords: &["food", "coffee", "cafe", "restaurant", "menu", "f&b", "bakery", "ẩm thực", "nhà hàng", "cà phê", "trà sữa", "đồ ăn"],
        atmosphere: "Appetizing warm cream & espresso tones, editorial serif flavor storytelling, tactile terracotta accents, rich food photography framing.",
        display_font: "Fraunces, Playfair Display, serif",
        body_font: "Be Vietnam Pro, Plus Jakarta Sans, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#FBF6EE",
        surface_light: "#FFFFFF",
        text_light: "#231914",
        muted_light: "#5E4D42",
        border_light: "#E6DAC8",
        bg_dark: "#17120F",
        surface_dark: "#241C17",
        text_dark: "#FAF3E8",
        muted_dark: "#BFA999",
        border_dark: "#3A2D25",
        primary: "#B53814",
        on_primary: "#FFFFFF",
        secondary: "#2F5233",
        accent: "#C27803",
        success: "#1F6F43",
        warning: "#B45309",
        danger: "#B91C1C",
        radius_sm: "6px",
        radius_md: "12px",
        radius_lg: "20px",
        shadow_card: "0 8px 24px rgba(35, 25, 20, 0.08)",
        motion_curve: "cubic-bezier(0.22, 1, 0.36, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Cold sterile blue-grey backgrounds that suppress appetite",
            "Low-resolution food thumbnails without clear pricing hierarchy",
        ],
    },
    StylePreset {
        id: "realestate-architecture",
        name: "Architectural Gallery (Real Estate & Interior)",
        category: "Real Estate & Architecture",
        keywords: &["real estate", "property", "architecture", "interior", "bất động sản", "nhà đất", "kiến trúc", "nội thất", "villa"],
        atmosphere: "Gallery-like architectural poise, warm travertine stone and deep forest pine, commanding editorial imagery and spatial clarity.",
        display_font: "Cormorant Garamond, Playfair Display, serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F7F5F0",
        surface_light: "#FFFFFF",
        text_light: "#191C1A",
        muted_light: "#525A54",
        border_light: "#DFDBD2",
        bg_dark: "#111412",
        surface_dark: "#1B201D",
        text_dark: "#F3F1EC",
        muted_dark: "#A3ABA5",
        border_dark: "#2E3631",
        primary: "#14532D",
        on_primary: "#FFFFFF",
        secondary: "#8C6D46",
        accent: "#9A7B4F",
        success: "#166534",
        warning: "#A16207",
        danger: "#B91C1C",
        radius_sm: "4px",
        radius_md: "8px",
        radius_lg: "14px",
        shadow_card: "0 10px 30px rgba(25, 28, 26, 0.07)",
        motion_curve: "cubic-bezier(0.22, 1, 0.36, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Cramped multi-column property spec grids without scannable icons",
            "Overlaid text directly on bright photos without dark gradient scrim",
        ],
    },
    StylePreset {
        id: "consumer-social",
        name: "Vibrant Mobile Social (Creator & Community App)",
        category: "Mobile Consumer & Social",
        keywords: &["social", "chat", "community", "creator", "music", "video", "mạng xã hội", "ứng dụng", "mobile app", "consumer"],
        atmosphere: "Thumb-first mobile fluency, crisp canvas framing user media, expressive coral-rose action triggers, buttery spring gestures.",
        display_font: "Plus Jakarta Sans, SF Pro Rounded, sans-serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#FFFFFF",
        surface_light: "#F6F7F9",
        text_light: "#111317",
        muted_light: "#545B69",
        border_light: "#E4E7EC",
        bg_dark: "#0A0B0E",
        surface_dark: "#16181E",
        text_dark: "#F8FAFC",
        muted_dark: "#9CA3AF",
        border_dark: "#272B36",
        primary: "#E11D48",
        on_primary: "#FFFFFF",
        secondary: "#2563EB",
        accent: "#F59E0B",
        success: "#16A34A",
        warning: "#D97706",
        danger: "#DC2626",
        radius_sm: "10px",
        radius_md: "16px",
        radius_lg: "24px",
        shadow_card: "0 4px 16px rgba(17, 19, 23, 0.07)",
        motion_curve: "cubic-bezier(0.34, 1.56, 0.64, 1)",
        preferred_mode: "adaptive",
        anti_patterns: &[
            "Primary actions placed in top-left out of thumb reach",
            "More than 5 tabs in mobile bottom navigation bar",
        ],
    },
    StylePreset {
        id: "fitness-sport",
        name: "Kinetic Carbon Sport (Fitness, Running & Wearables)",
        category: "Fitness & Sports",
        keywords: &["fitness", "sport", "gym", "workout", "run", "thể thao", "tập luyện", "wearable", "health tracker"],
        atmosphere: "High-energy kinetic focus, deep carbon surfaces, bold condensed athletic numbers, electric volt highlights for active telemetry.",
        display_font: "Barlow Condensed, Space Grotesk, sans-serif",
        body_font: "Inter, Be Vietnam Pro, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F5F7F5",
        surface_light: "#FFFFFF",
        text_light: "#111613",
        muted_light: "#4A554E",
        border_light: "#D9E0DB",
        bg_dark: "#0B0E0C",
        surface_dark: "#151A17",
        text_dark: "#F4F7F5",
        muted_dark: "#9AA69E",
        border_dark: "#263029",
        primary: "#3F6212",
        on_primary: "#FFFFFF",
        secondary: "#15803D",
        accent: "#84CC16",
        success: "#22C55E",
        warning: "#EAB308",
        danger: "#EF4444",
        radius_sm: "8px",
        radius_md: "14px",
        radius_lg: "22px",
        shadow_card: "0 8px 28px rgba(0, 0, 0, 0.35)",
        motion_curve: "cubic-bezier(0.2, 0.9, 0.3, 1)",
        preferred_mode: "dark",
        anti_patterns: &[
            "Using neon lime text directly on white background (fails WCAG)",
            "Small metrics illegible while moving/exercising",
        ],
    },
    StylePreset {
        id: "corporate-executive",
        name: "Executive Boardroom (Enterprise, Consulting & Gov)",
        category: "Enterprise & Executive",
        keywords: &["enterprise", "corporate", "executive", "consulting", "doanh nghiệp", "công ty", "tập đoàn", "erp", "crm", "báo cáo"],
        atmosphere: "Measured institutional authority, structured grid cadence, deep royal navy & cool slate hierarchy, boardroom-ready precision.",
        display_font: "Merriweather, Be Vietnam Pro, serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F8FAFC",
        surface_light: "#FFFFFF",
        text_light: "#0F172A",
        muted_light: "#475569",
        border_light: "#CBD5E1",
        bg_dark: "#0B1220",
        surface_dark: "#141E33",
        text_dark: "#F1F5F9",
        muted_dark: "#94A3B8",
        border_dark: "#253451",
        primary: "#1E3A8A",
        on_primary: "#FFFFFF",
        secondary: "#0F766E",
        accent: "#B45309",
        success: "#15803D",
        warning: "#B45309",
        danger: "#B91C1C",
        radius_sm: "4px",
        radius_md: "8px",
        radius_lg: "12px",
        shadow_card: "0 4px 16px rgba(15, 23, 42, 0.06)",
        motion_curve: "cubic-bezier(0.25, 1, 0.5, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Over-animated playful bounces in executive dashboards",
            "Dense tables without zebra striping or clear alignment",
        ],
    },
    StylePreset {
        id: "vietnamese-heritage",
        name: "Vietnamese Craft Heritage (Culture, Tea, Artisan & Tet)",
        category: "Cultural & Brand Heritage",
        keywords: &["việt nam", "vietnam", "truyền thống", "tết", "lễ hội", "trà", "gốm", "thủ công", "heritage", "artisan", "craft"],
        atmosphere: "Warm handmade Dó paper ivory, deep Son Mài lacquer crimson, antique bronze gold detailing, refined Vietnamese diacritic typography.",
        display_font: "Playfair Display, Be Vietnam Pro, serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#FDF8F0",
        surface_light: "#FFFFFF",
        text_light: "#241713",
        muted_light: "#5E4B43",
        border_light: "#E6D8C5",
        bg_dark: "#1A110E",
        surface_dark: "#261915",
        text_dark: "#FDF5E8",
        muted_dark: "#C7B2A3",
        border_dark: "#402C24",
        primary: "#991B1B",
        on_primary: "#FFFFFF",
        secondary: "#92400E",
        accent: "#B45309",
        success: "#166534",
        warning: "#B45309",
        danger: "#B91C1C",
        radius_sm: "4px",
        radius_md: "10px",
        radius_lg: "16px",
        shadow_card: "0 8px 26px rgba(36, 23, 19, 0.08)",
        motion_curve: "cubic-bezier(0.22, 1, 0.36, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Using fonts with broken Vietnamese diacritics (ă, â, đ, ơ, ư)",
            "Garish bright red + neon yellow combinations lacking editorial balance",
        ],
    },
    StylePreset {
        id: "vietnamese-modern-saas",
        name: "Modern Vietnam SuperApp (Fintech, Retail & SaaS VN)",
        category: "Vietnamese Digital Product",
        keywords: &["superapp", "vn", "vietnamese", "tiếng việt", "bán lẻ", "sàn", "giao hàng", "logistics", "pos", "quản lý bán hàng"],
        atmosphere: "Ultra-clean Vietnamese digital craft with native Be Vietnam Pro legibility, confident sapphire trust, fast scannable action cards.",
        display_font: "Be Vietnam Pro, Plus Jakarta Sans, sans-serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F5F7FA",
        surface_light: "#FFFFFF",
        text_light: "#101828",
        muted_light: "#475467",
        border_light: "#E4E7EC",
        bg_dark: "#0C111D",
        surface_dark: "#161B26",
        text_dark: "#F5F5F6",
        muted_dark: "#94969C",
        border_dark: "#293040",
        primary: "#1D4ED8",
        on_primary: "#FFFFFF",
        secondary: "#0F766E",
        accent: "#EA580C",
        success: "#15803D",
        warning: "#B45309",
        danger: "#DC2626",
        radius_sm: "8px",
        radius_md: "12px",
        radius_lg: "18px",
        shadow_card: "0 4px 16px rgba(16, 24, 40, 0.06)",
        motion_curve: "cubic-bezier(0.2, 0.8, 0.2, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Crowding home screen with 20+ colorful micro-banners",
            "Clipped Vietnamese tone marks due to tight line-height (< 1.35)",
        ],
    },
    StylePreset {
        id: "poster-swiss-editorial",
        name: "Swiss International Graphic (Poster, Banner, Exhibition)",
        category: "Graphic Design & Print",
        keywords: &["poster", "banner", "flyer", "brochure", "exhibition", "event", "sự kiện", "quảng cáo", "social", "post", "story", "cover", "thumbnail", "áp phích"],
        atmosphere: "Museum-grade Swiss International Typographic Style: commanding asymmetric grid, monumental scale contrast, razor-clean margins, print-ready impact.",
        display_font: "Space Grotesk, Be Vietnam Pro, sans-serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F4F2EC",
        surface_light: "#FFFFFF",
        text_light: "#111111",
        muted_light: "#454545",
        border_light: "#111111",
        bg_dark: "#111111",
        surface_dark: "#1C1C1C",
        text_dark: "#F4F2EC",
        muted_dark: "#B5B3AD",
        border_dark: "#3A3A3A",
        primary: "#D91E36",
        on_primary: "#FFFFFF",
        secondary: "#111111",
        accent: "#EAB308",
        success: "#15803D",
        warning: "#CA8A04",
        danger: "#DC2626",
        radius_sm: "0px",
        radius_md: "4px",
        radius_lg: "8px",
        shadow_card: "none",
        motion_curve: "cubic-bezier(0.16, 1, 0.3, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Centering every single text block monotonously without grid tension",
            "Overlapping text onto busy backgrounds without contrast panel",
            "Crowding poster edges with zero safe print bleed/margin (< 6% padding)",
        ],
    },
    StylePreset {
        id: "brand-identity-modern",
        name: "Studio Brand Identity (Logo, Name Card, Brand Board, Deck)",
        category: "Brand Identity & Collateral",
        keywords: &["brand", "logo", "identity", "thương hiệu", "name card", "business card", "danh thiếp", "packaging", "bao bì", "pitch deck", "deck", "stationery"],
        atmosphere: "Cohesive visual identity craftsmanship: unmistakable geometric mark, disciplined 3-color brand architecture, crisp presentation grid.",
        display_font: "Plus Jakarta Sans, Be Vietnam Pro, sans-serif",
        body_font: "Be Vietnam Pro, Inter, sans-serif",
        mono_font: "JetBrains Mono, monospace",
        bg_light: "#F8F8F6",
        surface_light: "#FFFFFF",
        text_light: "#121316",
        muted_light: "#525560",
        border_light: "#E2E3E8",
        bg_dark: "#0F1014",
        surface_dark: "#181A20",
        text_dark: "#F6F7F9",
        muted_dark: "#9FA4B2",
        border_dark: "#2C303A",
        primary: "#18181B",
        on_primary: "#FFFFFF",
        secondary: "#2563EB",
        accent: "#D97706",
        success: "#15803D",
        warning: "#B45309",
        danger: "#DC2626",
        radius_sm: "6px",
        radius_md: "12px",
        radius_lg: "18px",
        shadow_card: "0 8px 28px rgba(18, 19, 22, 0.06)",
        motion_curve: "cubic-bezier(0.22, 1, 0.36, 1)",
        preferred_mode: "light",
        anti_patterns: &[
            "Complex logo shapes with fine lines that vanish at 24x24px favicon size",
            "More than 2 font families on a single brand board or business card",
        ],
    },
];

pub async fn exec_design_studio(
    args: &Value,
    cwd: &str,
    http: &reqwest::Client,
    browser: &BrowserManager,
) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list_styles")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "list_styles" | "styles" => Ok(exec_list_styles()),
        "search_intel" | "intel" | "search_ux" => exec_search_intel(args).await,
        "generate_design_system" | "design_system" => exec_generate_design_system(args, cwd).await,
        "audit_accessibility" | "audit_ui" | "audit" => exec_audit_accessibility(args, cwd),
        "render_preview" | "preview" | "mockup" => {
            exec_render_preview(args, cwd, http, browser).await
        }
        "export_svg_asset" | "export_asset" | "export_icons" => {
            exec_export_svg_asset(args, cwd, http, browser).await
        }
        _ => Err(format!(
            "Unsupported design_studio action '{action}'. Use: generate_design_system, search_intel, render_preview, audit_accessibility, export_svg_asset, list_styles."
        )),
    }
}

fn find_ui_ux_pro_max_script() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let candidates = [
        home.join(".agents/skills/ui-ux-pro-max/src/ui-ux-pro-max/scripts/search.py"),
        home.join(".agents/skills/ui-ux-pro-max/scripts/search.py"),
        home.join(".agent-command/hq_skills/ui-ux-pro-max/scripts/search.py"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn exec_list_styles() -> String {
    let mut out = format!(
        "HQ Design Studio Pro — {} Built-in Curated Design Systems:\n",
        STYLE_PRESETS.len()
    );
    for s in STYLE_PRESETS {
        out.push_str(&format!(
            "- `{}` ({}) — {} | Primary: {} | Fonts: {}\n",
            s.id, s.category, s.name, s.primary, s.display_font
        ));
    }
    if let Some(script) = find_ui_ux_pro_max_script() {
        out.push_str(&format!(
            "\nLocal `ui-ux-pro-max` Knowledge Engine: ACTIVE ({})\n  (194 industry palettes, 89 UI styles, 74 font pairings, 141 UX rules, 23 stacks)\n",
            script.display()
        ));
    } else {
        out.push_str("\nLocal `ui-ux-pro-max` Knowledge Engine: offline-fallback (using embedded 19-domain HQ Design Intelligence).\n");
    }
    out.push_str(
        "\nSupported render_preview presets: iphone (393x852), android (412x915), tablet (834x1194), desktop (1440x900), desktop_hd (1920x1080), poster_a4 (794x1123), social_square (1080x1080), social_story (1080x1920), banner_16_9 (1920x1080), og_card (1200x630), business_card (1050x600), brand_board (1600x1200), logo_square (1024x1024).\n",
    );
    out
}

fn select_style_preset(query: &str, style_hint: &str) -> &'static StylePreset {
    let hint_low = style_hint.trim().to_lowercase();
    if !hint_low.is_empty() {
        if let Some(exact) = STYLE_PRESETS.iter().find(|p| p.id == hint_low) {
            return exact;
        }
    }
    let combined = format!("{} {}", query.to_lowercase(), hint_low);
    let mut best: (&StylePreset, usize) = (&STYLE_PRESETS[0], 0);
    for p in STYLE_PRESETS {
        let mut score = 0usize;
        if !hint_low.is_empty() && p.id.contains(&hint_low) {
            score += 20;
        }
        if p.name.to_lowercase().contains(&hint_low) && !hint_low.is_empty() {
            score += 10;
        }
        for kw in p.keywords {
            if combined.contains(kw) {
                score += if kw.len() >= 5 { 5 } else { 3 };
            }
        }
        if score > best.1 {
            best = (p, score);
        }
    }
    if best.1 == 0 {
        // Default smart fallback: Modern SaaS / Vietnamese Modern if Vietnamese chars detected
        if has_vietnamese(&combined) {
            return STYLE_PRESETS
                .iter()
                .find(|p| p.id == "vietnamese-modern-saas")
                .unwrap_or(&STYLE_PRESETS[0]);
        }
        return &STYLE_PRESETS[1]; // linear-precision
    }
    best.0
}

fn has_vietnamese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c,
            'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư' | 'á' | 'à' | 'ả' | 'ã' | 'ạ' | 'ấ' | 'ầ'
                | 'ế' | 'ề' | 'ố' | 'ồ' | 'ớ' | 'ờ' | 'ứ' | 'ừ' | 'ệ' | 'ộ' | 'ợ' | 'ự'
        )
    })
}

/// Smart Parameter Inference: automatically infer target platform from query/project_name
/// when LLM omits the explicit `platform` field (eliminates wasted retry turns!).
pub fn infer_platform_from_query(text: &str) -> String {
    let low = text.to_lowercase();
    if low.contains("flutter") || low.contains("dart") {
        "flutter".to_string()
    } else if low.contains("swiftui") || low.contains("ios") || low.contains("macos") || low.contains("swift") {
        "swiftui".to_string()
    } else if low.contains("jetpack compose") || low.contains("compose") || low.contains("kotlin") || low.contains("android") {
        "compose".to_string()
    } else if low.contains("react native") || low.contains("react-native") || low.contains("expo") {
        "react-native".to_string()
    } else if low.contains("poster") || low.contains("banner") || low.contains("logo") || low.contains("brand") || low.contains("thương hiệu") || low.contains("name card") {
        "brand".to_string()
    } else {
        "web".to_string()
    }
}

async fn query_ui_ux_pro_max(query: &str, project_name: &str) -> Option<String> {
    let script = find_ui_ux_pro_max_script()?;
    let py = if cfg!(windows) { "python" } else { "python3" };
    let mut cmd = Command::new(py);
    cmd.arg(&script)
        .arg(query)
        .arg("--design-system")
        .arg("-p")
        .arg(project_name)
        .arg("-f")
        .arg("markdown");
    let out = timeout(Duration::from_secs(6), cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.len() < 80 {
        None
    } else {
        Some(truncate_chars(&text, 4500))
    }
}

/// Deep query into `ui-ux-pro-max` by `--domain` (style, color, typography, ux, chart, landing,
/// product, icons, react, web, motion) or `--stack` (23 stacks: flutter, swiftui, nextjs, shadcn...).
async fn exec_search_intel(args: &Value) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if query.is_empty() {
        return Err("Missing 'query' for design_studio search_intel.".to_string());
    }
    let domain = args
        .get("domain")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let stack = args
        .get("stack")
        .or_else(|| args.get("platform"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let max_results = args
        .get("max_results")
        .and_then(|v| v.as_u64())
        .map(|n| n.clamp(1, 10))
        .unwrap_or(5);

    if let Some(script) = find_ui_ux_pro_max_script() {
        let py = if cfg!(windows) { "python" } else { "python3" };
        let mut cmd = Command::new(py);
        cmd.arg(&script).arg(query);
        if !stack.is_empty() && domain.is_empty() {
            cmd.arg("--stack").arg(&stack);
        } else if !domain.is_empty() {
            cmd.arg("--domain").arg(&domain);
        }
        cmd.arg("-n").arg(max_results.to_string());
        if let Ok(Ok(out)) = timeout(Duration::from_secs(8), cmd.output()).await {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !text.is_empty() {
                    return Ok(format!(
                        "UI/UX Pro Max Intelligence (query='{query}', domain='{}', stack='{}'):\n\n{}",
                        if domain.is_empty() { "auto" } else { &domain },
                        if stack.is_empty() { "none" } else { &stack },
                        truncate_chars(&text, 9000)
                    ));
                }
            }
        }
    }

    // Offline fallback using embedded curated style library
    let preset = select_style_preset(query, "");
    Ok(format!(
        "HQ Design Intel (offline fallback — `ui-ux-pro-max` script not found locally):\n\
         - Best Matched Direction: `{}` — {} ({})\n\
         - Atmosphere: {}\n\
         - Palette: Light bg={} surface={} text={} primary={} | Dark bg={} surface={} text={}\n\
         - Typography: Display=`{}` | Body=`{}`\n\
         - Anti-Patterns to Avoid:\n  - {}\n",
        preset.id,
        preset.name,
        preset.category,
        preset.atmosphere,
        preset.bg_light,
        preset.surface_light,
        preset.text_light,
        preset.primary,
        preset.bg_dark,
        preset.surface_dark,
        preset.text_dark,
        preset.display_font,
        preset.body_font,
        preset.anti_patterns.join("\n  - ")
    ))
}

async fn exec_generate_design_system(args: &Value, cwd: &str) -> Result<String, String> {
    let project_name = args
        .get("project_name")
        .or_else(|| args.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("HQ Design Project")
        .trim();
    let query = args
        .get("query")
        .or_else(|| args.get("industry"))
        .or_else(|| args.get("description"))
        .and_then(|v| v.as_str())
        .unwrap_or("modern web application")
        .trim();
    let style_hint = args
        .get("style")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let explicit_platform = args
        .get("platform")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let platform = if !explicit_platform.is_empty() {
        explicit_platform
    } else {
        infer_platform_from_query(&format!("{project_name} {query}"))
    };
    let write_files = args
        .get("write_files")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let out_dir = resolve_design_dir(args.get("output_dir").and_then(|v| v.as_str()), cwd);

    let preset = select_style_preset(&format!("{project_name} {query} {platform}"), style_hint);
    let vi_mode = has_vietnamese(&format!("{project_name} {query}"))
        || args
            .get("locale")
            .and_then(|v| v.as_str())
            .map(|l| l.to_lowercase().starts_with("vi"))
            .unwrap_or(false);

    let display_font = if vi_mode && !preset.display_font.contains("Be Vietnam Pro") {
        format!("Be Vietnam Pro, {}", preset.display_font)
    } else {
        preset.display_font.to_string()
    };
    let body_font = if vi_mode && !preset.body_font.contains("Be Vietnam Pro") {
        format!("Be Vietnam Pro, {}", preset.body_font)
    } else {
        preset.body_font.to_string()
    };

    // Verify WCAG 2.2 contrast ratios mathematically
    let cr_light_text = contrast_ratio_hex(preset.text_light, preset.bg_light).unwrap_or(12.0);
    let cr_light_muted = contrast_ratio_hex(preset.muted_light, preset.bg_light).unwrap_or(5.0);
    let cr_dark_text = contrast_ratio_hex(preset.text_dark, preset.bg_dark).unwrap_or(12.0);
    let cr_dark_muted = contrast_ratio_hex(preset.muted_dark, preset.bg_dark).unwrap_or(5.0);
    let cr_primary_btn = contrast_ratio_hex(preset.on_primary, preset.primary).unwrap_or(4.6);

    let external_intel = query_ui_ux_pro_max(query, project_name).await;

    let tokens_code = build_platform_tokens(preset, &platform, &display_font, &body_font);
    let (token_filename, token_lang) = match platform.as_str() {
        "flutter" | "dart" => ("app_design_tokens.dart", "dart"),
        "swiftui" | "ios" | "macos" => ("DesignTokens.swift", "swift"),
        "compose" | "android" | "kotlin" => ("DesignTokens.kt", "kotlin"),
        "react-native" | "rn" | "expo" => ("designTokens.ts", "typescript"),
        "json" => ("design-tokens.json", "json"),
        _ => ("design-tokens.css", "css"),
    };

    let mut md = format!(
        "# DESIGN.md — {project_name}\n\n\
> Generated by **HQ Design Studio Pro** (Google Stitch 9-Section Standard + WCAG 2.2 Verified)\n\
> **Matched Direction:** `{}` — {} ({})\n\
> **Target Platform:** `{platform}` | **Preferred Mode:** `{}` | **Vietnamese Diacritics Safe:** `{vi_mode}`\n\n\
## 1. Visual Theme & Atmosphere\n\
{}\n\n\
## 2. Color Palette & Semantic Roles (WCAG 2.2 Verified)\n\n\
| Token | Light Mode | Dark Mode | Role |\n\
| :--- | :--- | :--- | :--- |\n\
| `--bg` | `{}` | `{}` | Primary canvas background |\n\
| `--surface` | `{}` | `{}` | Cards, sheets, elevated panels |\n\
| `--text` | `{}` | `{}` | Primary copy & headings |\n\
| `--muted` | `{}` | `{}` | Secondary labels & metadata |\n\
| `--border` | `{}` | `{}` | Hairline separators & input strokes |\n\
| `--primary` | `{}` | `{}` | Primary CTA & active focus |\n\
| `--on-primary` | `{}` | `{}` | Text/icons on primary fill |\n\
| `--secondary` | `{}` | `{}` | Secondary emphasis & links |\n\
| `--accent` | `{}` | `{}` | Highlights, badges, telemetry |\n\
| `--success` / `--warning` / `--danger` | `{}` / `{}` / `{}` | `{}` / `{}` / `{}` | Semantic status states |\n\n\
**WCAG 2.2 Mathematical Contrast Verification:**\n\
- Light `text` on `bg`: **{:.2}:1** ({})\n\
- Light `muted` on `bg`: **{:.2}:1** ({})\n\
- Dark `text` on `bg`: **{:.2}:1** ({})\n\
- Dark `muted` on `bg`: **{:.2}:1** ({})\n\
- Primary CTA `on-primary` on `primary`: **{:.2}:1** ({})\n\n\
## 3. Typography Rules\n\
- **Display / Headings:** `{display_font}` (tight tracking `-0.02em`, weight `600–700`)\n\
- **Body / UI:** `{body_font}` (line-height `1.5–1.6`, weight `400–500`)\n\
- **Monospace / Numbers:** `{}` (`font-variant-numeric: tabular-nums`)\n\
- **Type Scale (Major Third 1.25):** `xs 12px` · `sm 14px` · `base 16px` · `lg 20px` · `xl 25px` · `2xl 31px` · `3xl 39px` · `hero 48–64px`\n\
- **Vietnamese Safety:** Never use line-height below `1.35` on headings with stacked diacritics (ệ, ữ, ấ, ộ).\n\n\
## 4. Component Stylings\n\
- **Radius Scale:** `sm {}` · `md {}` · `lg {}`\n\
- **Buttons:** Min touch target `44×44px` (Mobile) / `40px` height (Web); clear hover, active (`scale(0.98)`), focus-visible ring (`2px solid --primary`).\n\
- **Cards:** 1px crisp border (`--border`), generous internal padding (`16–24px`), subtle elevation `{}`.\n\
- **Inputs:** Explicit visible label above input, `16px` min font-size on mobile (prevents iOS Safari auto-zoom), clear error state with icon + text.\n\n\
## 5. Layout Principles & Spacing Scale\n\
- **Base Unit:** 8pt spatial grid (`4, 8, 12, 16, 24, 32, 48, 64, 96px`).\n\
- **Web Breakpoints:** Mobile `< 640px` · Tablet `768px` · Desktop `1280px` · Wide `1440px` (max content width `1200–1280px`).\n\
- **Mobile Safe Areas:** Respect Top Status Bar / Dynamic Island + Bottom Home Indicator (`SafeArea` / `env(safe-area-inset-*)`), place primary actions in bottom thumb zone.\n\
- **Graphic / Print Collateral:** Minimum 6–8% outer safe margin, max 3 visual hierarchy tiers (Focal Headline → Supporting Subhead → Action/Metadata).\n\n\
## 6. Depth, Elevation & Motion Choreography\n\
- **Elevation Shadow:** `{}`\n\
- **Primary Curve:** `{}` (`150ms` micro-interactions, `260ms` drawers/sheets, `400ms` hero entrances).\n\
- **Accessibility:** Always honor `@media (prefers-reduced-motion: reduce)`.\n\n\
## 7. Anti-Slop Guardrails (Do's & Don'ts)\n",
        preset.id,
        preset.name,
        preset.category,
        preset.preferred_mode,
        preset.atmosphere,
        preset.bg_light, preset.bg_dark,
        preset.surface_light, preset.surface_dark,
        preset.text_light, preset.text_dark,
        preset.muted_light, preset.muted_dark,
        preset.border_light, preset.border_dark,
        preset.primary, preset.primary,
        preset.on_primary, preset.on_primary,
        preset.secondary, preset.secondary,
        preset.accent, preset.accent,
        preset.success, preset.warning, preset.danger,
        preset.success, preset.warning, preset.danger,
        cr_light_text, wcag_badge(cr_light_text),
        cr_light_muted, wcag_badge(cr_light_muted),
        cr_dark_text, wcag_badge(cr_dark_text),
        cr_dark_muted, wcag_badge(cr_dark_muted),
        cr_primary_btn, wcag_badge(cr_primary_btn),
        preset.mono_font,
        preset.radius_sm, preset.radius_md, preset.radius_lg,
        preset.shadow_card,
        preset.shadow_card,
        preset.motion_curve,
    );

    for ap in preset.anti_patterns {
        md.push_str(&format!("- **AVOID:** {ap}\n"));
    }
    md.push_str(
        "- **AVOID:** Generic AI clichés (gratuitous purple-pink gradients, sparkle emojis on buttons, 3 identical icon-in-circle cards without visual focal point).\n\n",
    );

    md.push_str(&format!(
        "## 8. Platform Implementation Tokens (`{token_filename}`)\n\n```{token_lang}\n{tokens_code}\n```\n\n\
## 9. Visual QA & Self-Critique Checklist\n\
1. Run `design_studio(action='audit_accessibility', path=...)` → zero Critical WCAG contrast or touch-target failures.\n\
2. Run `design_studio(action='render_preview', preset=...)` → visually inspect the rendered 2x Retina PNG for clipping, alignment, hierarchy, and whitespace balance.\n\
3. Verify both Light & Dark surfaces (or print bleed for Poster/Card/Brand assets) before final delivery.\n"
    ));

    if let Some(ext) = external_intel {
        md.push_str(&format!(
            "\n---\n\n## Appendix: Live `ui-ux-pro-max` Industry Intelligence\n\n{ext}\n"
        ));
    }

    let mut saved_paths = Vec::new();
    if write_files {
        fs::create_dir_all(&out_dir)
            .map_err(|e| format!("Failed creating output_dir '{}': {e}", out_dir.display()))?;
        let design_md_path = out_dir.join("DESIGN.md");
        fs::write(&design_md_path, &md)
            .map_err(|e| format!("Failed writing DESIGN.md: {e}"))?;
        saved_paths.push(design_md_path.display().to_string());

        let token_path = out_dir.join(token_filename);
        fs::write(&token_path, &tokens_code)
            .map_err(|e| format!("Failed writing {token_filename}: {e}"))?;
        saved_paths.push(token_path.display().to_string());
    }

    let mut resp = format!(
        "Generated Design System '{}' using preset `{}` ({}) for platform `{platform}`.\n\
WCAG 2.2 Check: Light text {:.2}:1 ({}), Dark text {:.2}:1 ({}), Primary CTA {:.2}:1 ({}).\n",
        project_name,
        preset.id,
        preset.name,
        cr_light_text,
        wcag_badge(cr_light_text),
        cr_dark_text,
        wcag_badge(cr_dark_text),
        cr_primary_btn,
        wcag_badge(cr_primary_btn)
    );
    if !saved_paths.is_empty() {
        resp.push_str(&format!("Saved files:\n- {}\n\n", saved_paths.join("\n- ")));
    }
    resp.push_str(&truncate_chars(&md, 9000));
    Ok(resp)
}

fn build_platform_tokens(
    p: &StylePreset,
    platform: &str,
    display_font: &str,
    body_font: &str,
) -> String {
    let hex_to_dart = |h: &str| format!("Color(0xFF{})", h.trim_start_matches('#').to_uppercase());
    match platform {
        "flutter" | "dart" => format!(
            "import 'package:flutter/material.dart';\n\n\
class AppDesignTokens {{\n\
  static const String displayFont = '{}';\n\
  static const String bodyFont = '{}';\n\n\
  static const Color primary = {};\n\
  static const Color onPrimary = {};\n\
  static const Color secondary = {};\n\
  static const Color accent = {};\n\
  static const Color success = {};\n\
  static const Color warning = {};\n\
  static const Color danger = {};\n\n\
  static ThemeData lightTheme() => ThemeData(\n\
        useMaterial3: true,\n\
        brightness: Brightness.light,\n\
        fontFamily: bodyFont,\n\
        scaffoldBackgroundColor: {},\n\
        colorScheme: const ColorScheme.light(\n\
          primary: primary,\n\
          onPrimary: onPrimary,\n\
          secondary: secondary,\n\
          surface: {},\n\
          onSurface: {},\n\
          outline: {},\n\
          error: danger,\n\
        ),\n\
      );\n\n\
  static ThemeData darkTheme() => ThemeData(\n\
        useMaterial3: true,\n\
        brightness: Brightness.dark,\n\
        fontFamily: bodyFont,\n\
        scaffoldBackgroundColor: {},\n\
        colorScheme: const ColorScheme.dark(\n\
          primary: primary,\n\
          onPrimary: onPrimary,\n\
          secondary: secondary,\n\
          surface: {},\n\
          onSurface: {},\n\
          outline: {},\n\
          error: danger,\n\
        ),\n\
      );\n\
}}",
            display_font.split(',').next().unwrap_or("Inter").trim(),
            body_font.split(',').next().unwrap_or("Inter").trim(),
            hex_to_dart(p.primary),
            hex_to_dart(p.on_primary),
            hex_to_dart(p.secondary),
            hex_to_dart(p.accent),
            hex_to_dart(p.success),
            hex_to_dart(p.warning),
            hex_to_dart(p.danger),
            hex_to_dart(p.bg_light),
            hex_to_dart(p.surface_light),
            hex_to_dart(p.text_light),
            hex_to_dart(p.border_light),
            hex_to_dart(p.bg_dark),
            hex_to_dart(p.surface_dark),
            hex_to_dart(p.text_dark),
            hex_to_dart(p.border_dark),
        ),
        "swiftui" | "ios" | "macos" => format!(
            "import SwiftUI\n\n\
enum DesignTokens {{\n\
    static let primary = Color(hex: \"{}\")\n\
    static let onPrimary = Color(hex: \"{}\")\n\
    static let secondary = Color(hex: \"{}\")\n\
    static let accent = Color(hex: \"{}\")\n\
    static let bgLight = Color(hex: \"{}\")\n\
    static let surfaceLight = Color(hex: \"{}\")\n\
    static let textLight = Color(hex: \"{}\")\n\
    static let bgDark = Color(hex: \"{}\")\n\
    static let surfaceDark = Color(hex: \"{}\")\n\
    static let textDark = Color(hex: \"{}\")\n\
    static let radiusMd: CGFloat = {}\n\
    static let radiusLg: CGFloat = {}\n\
}}\n",
            p.primary,
            p.on_primary,
            p.secondary,
            p.accent,
            p.bg_light,
            p.surface_light,
            p.text_light,
            p.bg_dark,
            p.surface_dark,
            p.text_dark,
            p.radius_md.trim_end_matches("px"),
            p.radius_lg.trim_end_matches("px"),
        ),
        "compose" | "android" | "kotlin" => format!(
            "package ui.theme\n\n\
import androidx.compose.material3.darkColorScheme\n\
import androidx.compose.material3.lightColorScheme\n\
import androidx.compose.ui.graphics.Color\n\n\
val BrandPrimary = Color(0xFF{})\n\
val BrandOnPrimary = Color(0xFF{})\n\
val BrandSecondary = Color(0xFF{})\n\
val BrandAccent = Color(0xFF{})\n\n\
val AppLightColors = lightColorScheme(\n\
    primary = BrandPrimary,\n\
    onPrimary = BrandOnPrimary,\n\
    secondary = BrandSecondary,\n\
    background = Color(0xFF{}),\n\
    surface = Color(0xFF{}),\n\
    onBackground = Color(0xFF{}),\n\
    onSurface = Color(0xFF{}),\n\
    outline = Color(0xFF{}),\n\
)\n\n\
val AppDarkColors = darkColorScheme(\n\
    primary = BrandPrimary,\n\
    onPrimary = BrandOnPrimary,\n\
    secondary = BrandSecondary,\n\
    background = Color(0xFF{}),\n\
    surface = Color(0xFF{}),\n\
    onBackground = Color(0xFF{}),\n\
    onSurface = Color(0xFF{}),\n\
    outline = Color(0xFF{}),\n\
)\n",
            p.primary.trim_start_matches('#'),
            p.on_primary.trim_start_matches('#'),
            p.secondary.trim_start_matches('#'),
            p.accent.trim_start_matches('#'),
            p.bg_light.trim_start_matches('#'),
            p.surface_light.trim_start_matches('#'),
            p.text_light.trim_start_matches('#'),
            p.text_light.trim_start_matches('#'),
            p.border_light.trim_start_matches('#'),
            p.bg_dark.trim_start_matches('#'),
            p.surface_dark.trim_start_matches('#'),
            p.text_dark.trim_start_matches('#'),
            p.text_dark.trim_start_matches('#'),
            p.border_dark.trim_start_matches('#'),
        ),
        "react-native" | "rn" | "expo" => format!(
            "export const designTokens = {{\n\
  fonts: {{ display: '{}', body: '{}', mono: '{}' }},\n\
  radius: {{ sm: {}, md: {}, lg: {} }},\n\
  colors: {{\n\
    primary: '{}', onPrimary: '{}', secondary: '{}', accent: '{}',\n\
    success: '{}', warning: '{}', danger: '{}',\n\
    light: {{ bg: '{}', surface: '{}', text: '{}', muted: '{}', border: '{}' }},\n\
    dark:  {{ bg: '{}', surface: '{}', text: '{}', muted: '{}', border: '{}' }},\n\
  }},\n\
}} as const;\n",
            display_font.split(',').next().unwrap_or("Inter").trim(),
            body_font.split(',').next().unwrap_or("Inter").trim(),
            p.mono_font.split(',').next().unwrap_or("monospace").trim(),
            p.radius_sm.trim_end_matches("px"),
            p.radius_md.trim_end_matches("px"),
            p.radius_lg.trim_end_matches("px"),
            p.primary, p.on_primary, p.secondary, p.accent,
            p.success, p.warning, p.danger,
            p.bg_light, p.surface_light, p.text_light, p.muted_light, p.border_light,
            p.bg_dark, p.surface_dark, p.text_dark, p.muted_dark, p.border_dark,
        ),
        "json" => serde_json::to_string_pretty(&json!({
            "preset": p.id,
            "name": p.name,
            "fonts": { "display": display_font, "body": body_font, "mono": p.mono_font },
            "radius": { "sm": p.radius_sm, "md": p.radius_md, "lg": p.radius_lg },
            "motion": p.motion_curve,
            "colors": {
                "primary": p.primary,
                "onPrimary": p.on_primary,
                "secondary": p.secondary,
                "accent": p.accent,
                "success": p.success,
                "warning": p.warning,
                "danger": p.danger,
                "light": { "bg": p.bg_light, "surface": p.surface_light, "text": p.text_light, "muted": p.muted_light, "border": p.border_light },
                "dark": { "bg": p.bg_dark, "surface": p.surface_dark, "text": p.text_dark, "muted": p.muted_dark, "border": p.border_dark },
            }
        }))
        .unwrap_or_default(),
        _ => format!(
            ":root {{\n\
  --font-display: {display_font};\n\
  --font-body: {body_font};\n\
  --font-mono: {};\n\
  --bg: {};\n\
  --surface: {};\n\
  --text: {};\n\
  --muted: {};\n\
  --border: {};\n\
  --primary: {};\n\
  --on-primary: {};\n\
  --secondary: {};\n\
  --accent: {};\n\
  --success: {};\n\
  --warning: {};\n\
  --danger: {};\n\
  --radius-sm: {};\n\
  --radius-md: {};\n\
  --radius-lg: {};\n\
  --shadow-card: {};\n\
  --ease-out: {};\n\
}}\n\n\
@media (prefers-color-scheme: dark) {{\n\
  :root[data-theme='auto'], .dark {{\n\
    --bg: {};\n\
    --surface: {};\n\
    --text: {};\n\
    --muted: {};\n\
    --border: {};\n\
  }}\n\
}}\n",
            p.mono_font,
            p.bg_light, p.surface_light, p.text_light, p.muted_light, p.border_light,
            p.primary, p.on_primary, p.secondary, p.accent,
            p.success, p.warning, p.danger,
            p.radius_sm, p.radius_md, p.radius_lg,
            p.shadow_card, p.motion_curve,
            p.bg_dark, p.surface_dark, p.text_dark, p.muted_dark, p.border_dark,
        ),
    }
}

/// Parse #RGB, #RRGGBB, or rgb(r,g,b) into normalized (r, g, b) in 0..=255.
pub fn parse_color_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let s = raw.trim();
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 3 {
            let r = u8::from_str_radix(&hex[0..1].repeat(2), 16).ok()?;
            let g = u8::from_str_radix(&hex[1..2].repeat(2), 16).ok()?;
            let b = u8::from_str_radix(&hex[2..3].repeat(2), 16).ok()?;
            return Some((r, g, b));
        } else if hex.len() == 6 || hex.len() == 8 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some((r, g, b));
        }
    }
    let low = s.to_lowercase();
    if let Some(inner) = low
        .strip_prefix("rgb(")
        .or_else(|| low.strip_prefix("rgba("))
        .and_then(|v| v.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() >= 3 {
            let r = parts[0].trim().parse::<u8>().ok()?;
            let g = parts[1].trim().parse::<u8>().ok()?;
            let b = parts[2].trim().parse::<u8>().ok()?;
            return Some((r, g, b));
        }
    }
    None
}

fn srgb_channel_linear(c: u8) -> f64 {
    let v = c as f64 / 255.0;
    if v <= 0.03928 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

pub fn relative_luminance(rgb: (u8, u8, u8)) -> f64 {
    0.2126 * srgb_channel_linear(rgb.0)
        + 0.7152 * srgb_channel_linear(rgb.1)
        + 0.0722 * srgb_channel_linear(rgb.2)
}

/// Exact WCAG 2.2 contrast ratio (range 1.0 ..= 21.0).
pub fn contrast_ratio_hex(fg: &str, bg: &str) -> Option<f64> {
    let l1 = relative_luminance(parse_color_rgb(fg)?);
    let l2 = relative_luminance(parse_color_rgb(bg)?);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    Some((hi + 0.05) / (lo + 0.05))
}

fn wcag_badge(ratio: f64) -> &'static str {
    if ratio >= 7.0 {
        "PASS AAA"
    } else if ratio >= 4.5 {
        "PASS AA"
    } else if ratio >= 3.0 {
        "PASS AA-Large ONLY"
    } else {
        "FAIL WCAG"
    }
}

fn exec_audit_accessibility(args: &Value, cwd: &str) -> Result<String, String> {
    let mut findings: Vec<(String, String)> = Vec::new(); // (severity, message)
    let mut contrast_lines: Vec<String> = Vec::new();
    let mut penalty: i32 = 0;

    // 1. Direct color pair contrast checks
    if let (Some(fg), Some(bg)) = (
        args.get("fg").and_then(|v| v.as_str()),
        args.get("bg").and_then(|v| v.as_str()),
    ) {
        if let Some(ratio) = contrast_ratio_hex(fg, bg) {
            let badge = wcag_badge(ratio);
            contrast_lines.push(format!("- `{fg}` on `{bg}` → **{ratio:.2}:1** [{badge}]"));
            if ratio < 3.0 {
                penalty += 25;
                findings.push((
                    "CRITICAL".into(),
                    format!("Contrast {fg} on {bg} is {ratio:.2}:1 (< 3.0:1 fails even large text/UI)."),
                ));
            } else if ratio < 4.5 {
                penalty += 12;
                findings.push((
                    "HIGH".into(),
                    format!("Contrast {fg} on {bg} is {ratio:.2}:1 (< 4.5:1 fails WCAG AA normal text; only valid for >=18pt/24px or bold >=14pt/18.66px)."),
                ));
            }
        } else {
            return Err(format!("Cannot parse fg='{fg}' or bg='{bg}'. Use #RRGGBB, #RGB, or rgb(r,g,b)."));
        }
    }

    if let Some(pairs) = args.get("color_pairs").and_then(|v| v.as_array()) {
        for item in pairs {
            let fg = item.get("fg").and_then(|v| v.as_str()).unwrap_or("");
            let bg = item.get("bg").and_then(|v| v.as_str()).unwrap_or("");
            let label = item.get("label").and_then(|v| v.as_str()).unwrap_or("pair");
            if let Some(ratio) = contrast_ratio_hex(fg, bg) {
                let badge = wcag_badge(ratio);
                contrast_lines.push(format!("- **{label}**: `{fg}` on `{bg}` → **{ratio:.2}:1** [{badge}]"));
                if ratio < 3.0 {
                    penalty += 20;
                    findings.push(("CRITICAL".into(), format!("{label}: {fg} on {bg} = {ratio:.2}:1 (FAIL WCAG).")));
                } else if ratio < 4.5 {
                    penalty += 10;
                    findings.push(("HIGH".into(), format!("{label}: {fg} on {bg} = {ratio:.2}:1 (AA-Large only; raise to >=4.5:1 for body text).")));
                }
            }
        }
    }

    // 2. Static UI/Accessibility/Anti-Slop scan on file or inline code
    let mut scanned_label = String::new();
    let code_opt: Option<String> = if let Some(p_raw) = args.get("path").and_then(|v| v.as_str()) {
        let p = resolve_path(cwd, p_raw);
        scanned_label = p.display().to_string();
        Some(
            fs::read_to_string(&p)
                .map_err(|e| format!("Cannot read '{}' for UI audit: {e}", p.display()))?,
        )
    } else if let Some(inline) = args
        .get("code")
        .or_else(|| args.get("html"))
        .and_then(|v| v.as_str())
    {
        scanned_label = "inline snippet".to_string();
        Some(inline.to_string())
    } else {
        None
    };

    if let Some(code) = code_opt {
        let low = code.to_lowercase();
        let is_html = low.contains("<html") || low.contains("<body") || low.contains("<div") || low.contains("<button");
        let is_flutter = code.contains("Widget build(") || code.contains("Scaffold(") || code.contains("ThemeData(");

        if is_html && low.contains("<html") && !low.contains("name=\"viewport\"") && !low.contains("name='viewport'") {
            penalty += 10;
            findings.push(("HIGH".into(), "Missing `<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">` — breaks responsive mobile layout.".into()));
        }

        // Check <img> without alt
        if let Ok(re_img) = Regex::new(r"(?i)<img\b[^>]*>") {
            let mut missing_alt = 0usize;
            for m in re_img.find_iter(&code) {
                if !m.as_str().to_lowercase().contains("alt=") {
                    missing_alt += 1;
                }
            }
            if missing_alt > 0 {
                penalty += (missing_alt as i32 * 8).min(20);
                findings.push(("CRITICAL".into(), format!("Found {missing_alt} `<img>` tag(s) missing `alt` attribute (WCAG 1.1.1).")));
            }
        }

        // Check tiny font sizes (< 11px) in CSS or Flutter
        if let Ok(re_fs) = Regex::new(r"(?i)font-?size\s*[:=]\s*([0-9]+(?:\.[0-9]+)?)\s*(px)?") {
            let mut tiny = 0usize;
            for cap in re_fs.captures_iter(&code) {
                if let Ok(sz) = cap[1].parse::<f64>() {
                    if sz > 0.0 && sz < 11.0 {
                        tiny += 1;
                    }
                }
            }
            if tiny > 0 {
                penalty += 10;
                findings.push(("HIGH".into(), format!("Found {tiny} font-size declaration(s) below 11px — hurts legibility on mobile & HiDPI displays.")));
            }
        }

        // Check AI-slop clichés
        if low.contains("#667eea") && low.contains("#764ba2") {
            penalty += 8;
            findings.push(("MEDIUM".into(), "Detected overused generic AI-slop purple gradient (#667eea -> #764ba2). Switch to an intentional domain palette.".into()));
        }

        // Check button touch target hints in inline CSS/Flutter
        if is_flutter && code.contains("Scaffold(") && !code.contains("SafeArea") {
            penalty += 10;
            findings.push(("HIGH".into(), "Flutter `Scaffold` detected without `SafeArea` — content may collide with Dynamic Island / Home Indicator.".into()));
        }

        // Check reduced-motion when keyframes exist
        if low.contains("@keyframes") && !low.contains("prefers-reduced-motion") {
            penalty += 5;
            findings.push(("TIP".into(), "CSS `@keyframes` found without `@media (prefers-reduced-motion: reduce)` fallback.".into()));
        }

        // Extract CSS custom properties --bg & --text if present and auto-verify contrast!
        if let (Some(bg_v), Some(txt_v)) = (
            extract_css_var(&code, "--bg"),
            extract_css_var(&code, "--text"),
        ) {
            if let Some(r) = contrast_ratio_hex(&txt_v, &bg_v) {
                contrast_lines.push(format!("- Auto-detected `--text` (`{txt_v}`) on `--bg` (`{bg_v}`) → **{r:.2}:1** [{}]", wcag_badge(r)));
                if r < 4.5 {
                    penalty += 15;
                    findings.push(("CRITICAL".into(), format!("CSS tokens `--text` ({txt_v}) on `--bg` ({bg_v}) = {r:.2}:1 (< 4.5:1 AA).")));
                }
            }
        }
        if let (Some(p_v), Some(op_v)) = (
            extract_css_var(&code, "--primary"),
            extract_css_var(&code, "--on-primary"),
        ) {
            if let Some(r) = contrast_ratio_hex(&op_v, &p_v) {
                contrast_lines.push(format!("- Auto-detected `--on-primary` (`{op_v}`) on `--primary` (`{p_v}`) → **{r:.2}:1** [{}]", wcag_badge(r)));
                if r < 4.5 {
                    penalty += 12;
                    findings.push(("HIGH".into(), format!("CTA contrast `--on-primary` ({op_v}) on `--primary` ({p_v}) = {r:.2}:1 (< 4.5:1 AA).")));
                }
            }
        }
    }

    if contrast_lines.is_empty() && scanned_label.is_empty() {
        return Err("Provide `fg` & `bg`, `color_pairs`, `path`, or `code`/`html` for audit_accessibility.".to_string());
    }

    let score = (100 - penalty).clamp(0, 100);
    let grade = match score {
        95..=100 => "A+ (Studio Craft)",
        85..=94 => "A (Production Ready)",
        75..=84 => "B (Good — Minor Polish Needed)",
        60..=74 => "C (Needs Accessibility Fixes)",
        _ => "D (Fails Quality Bar)",
    };

    let mut out = format!(
        "HQ Design Accessibility & Quality Audit — Score: **{score}/100** ({grade})\n"
    );
    if !scanned_label.is_empty() {
        out.push_str(&format!("Target: {scanned_label}\n"));
    }
    if !contrast_lines.is_empty() {
        out.push_str("\n### WCAG 2.2 Contrast Verification\n");
        for l in &contrast_lines {
            out.push_str(l);
            out.push('\n');
        }
    }
    if findings.is_empty() {
        out.push_str("\n### Findings\n- No Critical/High accessibility or anti-slop issues detected.\n");
    } else {
        out.push_str(&format!("\n### Findings ({})\n", findings.len()));
        for (sev, msg) in findings {
            out.push_str(&format!("- **[{sev}]** {msg}\n"));
        }
    }
    Ok(out)
}

fn extract_css_var(code: &str, var_name: &str) -> Option<String> {
    let pat = format!(r"{}\s*:\s*(#[0-9a-fA-F]{{3,8}}|rgba?\([^\)]+\))", regex::escape(var_name));
    let re = Regex::new(&pat).ok()?;
    let cap = re.captures(code)?;
    Some(cap[1].trim().to_string())
}

fn preset_dimensions(preset: &str) -> (u32, u32, f64, bool) {
    // Returns (width, height, scale, mobile)
    match preset.trim().to_lowercase().as_str() {
        "iphone" | "iphone_16_pro" | "ios" | "mobile" => (393, 852, 2.0, true),
        "android" | "pixel" => (412, 915, 2.0, true),
        "tablet" | "ipad" => (834, 1194, 2.0, true),
        "desktop_hd" | "1080p" => (1920, 1080, 1.5, false),
        "poster_a4" | "poster" | "a4" => (794, 1123, 2.0, false),
        "social_square" | "instagram_post" | "square" => (1080, 1080, 1.5, false),
        "social_story" | "instagram_story" | "tiktok" | "story" => (1080, 1920, 1.25, false),
        "banner_16_9" | "banner" | "youtube_thumb" | "slide" => (1280, 720, 2.0, false),
        "og_card" | "social_card" => (1200, 630, 2.0, false),
        "business_card" | "name_card" => (1050, 600, 2.0, false),
        "brand_board" => (1600, 1200, 1.5, false),
        "logo_square" | "icon" => (1024, 1024, 2.0, false),
        _ => (1440, 900, 2.0, false), // desktop default
    }
}

async fn exec_render_preview(
    args: &Value,
    cwd: &str,
    http: &reqwest::Client,
    browser: &BrowserManager,
) -> Result<String, String> {
    let preset = args
        .get("preset")
        .or_else(|| args.get("device"))
        .and_then(|v| v.as_str())
        .unwrap_or("desktop");
    let (def_w, def_h, def_scale, def_mobile) = preset_dimensions(preset);
    let width = args
        .get("width")
        .and_then(|v| v.as_u64())
        .map(|n| n as u32)
        .unwrap_or(def_w);
    let height = args
        .get("height")
        .and_then(|v| v.as_u64())
        .map(|n| n as u32)
        .unwrap_or(def_h);
    let scale = args
        .get("scale")
        .and_then(|v| v.as_f64())
        .unwrap_or(def_scale);
    let full_page = args
        .get("full_page")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let export_pdf = args
        .get("export_pdf")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let device_frame = args
        .get("device_frame")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let bg_color = args
        .get("background")
        .and_then(|v| v.as_str())
        .unwrap_or("#FFFFFF");

    let previews_dir = state_dir().join("design_previews");
    let _ = fs::create_dir_all(&previews_dir);
    let ts = Utc::now().format("%Y%m%d_%H%M%S");
    let slug = sanitize_slug(
        args.get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(preset),
    );

    let out_png = if let Some(raw_out) = args.get("output_path").and_then(|v| v.as_str()) {
        let p = resolve_path(cwd, raw_out);
        if p.extension().and_then(|e| e.to_str()).unwrap_or("").eq_ignore_ascii_case("png") {
            p
        } else {
            p.with_extension("png")
        }
    } else {
        previews_dir.join(format!("{slug}_{ts}.png"))
    };

    let out_pdf = if export_pdf {
        Some(out_png.with_extension("pdf"))
    } else {
        None
    };

    // Determine source HTML path (or create temporary wrapper for SVG / inline HTML / Device Frame)
    let mut temp_html: Option<PathBuf> = None;
    let render_html_path: PathBuf;

    if let Some(raw_path) = args
        .get("path")
        .or_else(|| args.get("html_path"))
        .and_then(|v| v.as_str())
    {
        let src = resolve_path(cwd, raw_path);
        if !src.is_file() {
            return Err(format!("Source file not found: {}", src.display()));
        }
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext == "svg" {
            let svg_code = fs::read_to_string(&src)
                .map_err(|e| format!("Cannot read SVG '{}': {e}", src.display()))?;
            let wrapped = wrap_svg_html(&svg_code, bg_color);
            let tmp = previews_dir.join(format!("tmp_svg_{slug}_{ts}.html"));
            fs::write(&tmp, wrapped).map_err(|e| format!("Failed writing SVG harness: {e}"))?;
            render_html_path = tmp.clone();
            temp_html = Some(tmp);
        } else {
            render_html_path = src;
        }
    } else if let Some(svg) = args.get("svg").and_then(|v| v.as_str()) {
        let wrapped = wrap_svg_html(svg, bg_color);
        let tmp = previews_dir.join(format!("tmp_svg_{slug}_{ts}.html"));
        fs::write(&tmp, wrapped).map_err(|e| format!("Failed writing SVG harness: {e}"))?;
        render_html_path = tmp.clone();
        temp_html = Some(tmp);
    } else if let Some(html) = args.get("html").and_then(|v| v.as_str()) {
        let final_html = if device_frame && def_mobile {
            wrap_mobile_device_frame(html, width, height, preset)
        } else {
            html.to_string()
        };
        let saved_html = out_png.with_extension("html");
        if let Some(parent) = saved_html.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&saved_html, final_html)
            .map_err(|e| format!("Failed saving HTML source '{}': {e}", saved_html.display()))?;
        render_html_path = saved_html;
    } else {
        return Err("Provide `path` (HTML/SVG file), `html` string, or `svg` string for render_preview.".to_string());
    }

    let (eff_w, eff_h) = if device_frame && def_mobile {
        (width + 96, height + 116)
    } else {
        (width, height)
    };

    let cfg = HqAgentConfig::load_or_create();
    let (png_bytes, pdf_bytes) = browser
        .capture_html_preview(
            http,
            &cfg.browser.cdp_url,
            cfg.browser.cdp_port,
            &render_html_path,
            &out_png,
            eff_w,
            eff_h,
            scale,
            full_page,
            def_mobile && !device_frame,
            out_pdf.as_deref(),
        )
        .await?;

    if let Some(t) = temp_html {
        let _ = fs::remove_file(t);
    }

    let mut msg = format!(
        "Rendered design preview ({preset}, {eff_w}x{eff_h} @ {scale}x Retina) -> {} ({png_bytes} bytes).\n",
        out_png.display()
    );
    if let (Some(pp), Some(pb)) = (out_pdf, pdf_bytes) {
        msg.push_str(&format!(
            "Exported print-ready PDF -> {} ({pb} bytes).\n",
            pp.display()
        ));
    }
    msg.push_str(&format!(
        "Inspect this rendered image visually for alignment, contrast, hierarchy, and clipping before final delivery.\n[HQ_VISION_IMAGE:{}]",
        out_png.display()
    ));
    Ok(msg)
}

async fn exec_export_svg_asset(
    args: &Value,
    cwd: &str,
    http: &reqwest::Client,
    browser: &BrowserManager,
) -> Result<String, String> {
    let svg_raw = if let Some(s) = args.get("svg").and_then(|v| v.as_str()) {
        s.to_string()
    } else if let Some(p_raw) = args
        .get("svg_path")
        .or_else(|| args.get("path"))
        .and_then(|v| v.as_str())
    {
        let p = resolve_path(cwd, p_raw);
        fs::read_to_string(&p)
            .map_err(|e| format!("Cannot read SVG '{}': {e}", p.display()))?
    } else {
        return Err("Provide `svg` markup or `svg_path` for export_svg_asset.".to_string());
    };

    if !svg_raw.to_lowercase().contains("<svg") {
        return Err("Invalid SVG content: missing `<svg` root element.".to_string());
    }

    let name = sanitize_slug(args.get("name").and_then(|v| v.as_str()).unwrap_or("brand_asset"));
    let out_dir = resolve_design_dir(args.get("output_dir").and_then(|v| v.as_str()), cwd);
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("Failed creating output_dir '{}': {e}", out_dir.display()))?;

    let svg_path = out_dir.join(format!("{name}.svg"));
    let normalized_svg = if svg_raw.contains("xmlns=") {
        svg_raw
    } else {
        svg_raw.replacen("<svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"", 1)
    };
    fs::write(&svg_path, &normalized_svg)
        .map_err(|e| format!("Failed writing SVG '{}': {e}", svg_path.display()))?;

    let bg = args
        .get("background")
        .and_then(|v| v.as_str())
        .unwrap_or("transparent");
    let kit = args
        .get("kit")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();

    let sizes: Vec<u32> = if let Some(arr) = args.get("sizes").and_then(|v| v.as_array()) {
        arr.iter()
            .filter_map(|v| v.as_u64().map(|n| n.clamp(16, 2048) as u32))
            .collect()
    } else {
        match kit.as_str() {
            "app_icon" | "app_icon_kit" => vec![60, 120, 180, 192, 512, 1024],
            "favicon" | "favicon_kit" => vec![16, 32, 48, 180, 512],
            _ => vec![256, 512, 1024],
        }
    };

    let tmp_html = out_dir.join(format!(".tmp_{name}.html"));
    fs::write(&tmp_html, wrap_svg_html(&normalized_svg, bg))
        .map_err(|e| format!("Failed creating SVG render harness: {e}"))?;

    let cfg = HqAgentConfig::load_or_create();
    let mut exported = vec![format!("SVG: {}", svg_path.display())];
    let mut showcase_png: Option<PathBuf> = None;

    for sz in sizes.iter().take(8) {
        let png_path = out_dir.join(format!("{name}_{sz}x{sz}.png"));
        let (bytes, _) = browser
            .capture_html_preview(
                http,
                &cfg.browser.cdp_url,
                cfg.browser.cdp_port,
                &tmp_html,
                &png_path,
                *sz,
                *sz,
                1.0,
                false,
                false,
                None,
            )
            .await?;
        exported.push(format!("PNG {sz}x{sz}: {} ({bytes} bytes)", png_path.display()));
        showcase_png = Some(png_path);
    }
    let _ = fs::remove_file(&tmp_html);

    let mut out = format!("Exported vector asset '{name}':\n- {}\n", exported.join("\n- "));
    if let Some(png) = showcase_png {
        out.push_str(&format!("[HQ_VISION_IMAGE:{}]", png.display()));
    }
    Ok(out)
}

fn wrap_svg_html(svg: &str, bg: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>\
        *{{box-sizing:border-box;margin:0;padding:0;}}\
        html,body{{width:100vw;height:100vh;background:{bg};display:flex;align-items:center;justify-content:center;overflow:hidden;}}\
        svg{{max-width:100%;max-height:100%;width:100%;height:100%;display:block;}}\
        </style></head><body>{svg}</body></html>"
    )
}

fn wrap_mobile_device_frame(inner_html: &str, w: u32, h: u32, preset: &str) -> String {
    let escaped = inner_html
        .replace('&', "&amp;")
        .replace('"', "&quot;");
    let is_ios = !preset.to_lowercase().contains("android") && !preset.to_lowercase().contains("pixel");
    let notch = if is_ios {
        "<div style=\"position:absolute;top:12px;left:50%;transform:translateX(-50%);width:116px;height:30px;background:#09090B;border-radius:18px;z-index:20;\"></div>"
    } else {
        "<div style=\"position:absolute;top:14px;left:50%;transform:translateX(-50%);width:14px;height:14px;background:#09090B;border-radius:50%;z-index:20;\"></div>"
    };
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><style>\
        *{{box-sizing:border-box;margin:0;padding:0;}}\
        body{{width:100vw;height:100vh;background:linear-gradient(145deg,#E2E8F0,#F8FAFC);display:flex;align-items:center;justify-content:center;font-family:system-ui,sans-serif;}}\
        .bezel{{position:relative;padding:14px;background:#111318;border-radius:52px;box-shadow:0 28px 70px rgba(15,23,42,0.32),0 0 0 2px #2E323D;}}\
        .screen{{position:relative;width:{w}px;height:{h}px;border-radius:40px;overflow:hidden;background:#FFF;}}\
        iframe{{width:100%;height:100%;border:0;display:block;}}\
        </style></head><body><div class=\"bezel\"><div class=\"screen\">{notch}<iframe srcdoc=\"{escaped}\"></iframe></div></div></body></html>"
    )
}

fn resolve_path(cwd: &str, raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." {
        return PathBuf::from(cwd);
    }
    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest)
    } else {
        PathBuf::from(trimmed)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        PathBuf::from(cwd).join(expanded)
    }
}

fn resolve_design_dir(raw: Option<&str>, cwd: &str) -> PathBuf {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => resolve_path(cwd, p),
        None => PathBuf::from(cwd).join("design-system"),
    }
}

fn sanitize_slug(raw: &str) -> String {
    let s: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "design".to_string()
    } else {
        trimmed.chars().take(40).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wcag_contrast_math_is_exact() {
        let bw = contrast_ratio_hex("#000000", "#FFFFFF").unwrap();
        assert!((bw - 21.0).abs() < 0.01, "expected 21:1, got {bw}");
        let same = contrast_ratio_hex("#336699", "#336699").unwrap();
        assert!((same - 1.0).abs() < 0.001);
        let aa = contrast_ratio_hex("#595959", "#FFFFFF").unwrap();
        assert!(aa >= 7.0, "expected >=7.0, got {aa}");
        let rgb = contrast_ratio_hex("rgb(15, 23, 42)", "#FFFFFF").unwrap();
        assert!(rgb > 15.0);
    }

    #[test]
    fn all_builtin_presets_pass_wcag_aa() {
        for p in STYLE_PRESETS {
            let cr_l = contrast_ratio_hex(p.text_light, p.bg_light).unwrap();
            let cr_d = contrast_ratio_hex(p.text_dark, p.bg_dark).unwrap();
            let cr_cta = contrast_ratio_hex(p.on_primary, p.primary).unwrap();
            assert!(
                cr_l >= 7.0,
                "Preset {} light text contrast too low: {cr_l:.2}",
                p.id
            );
            assert!(
                cr_d >= 7.0,
                "Preset {} dark text contrast too low: {cr_d:.2}",
                p.id
            );
            assert!(
                cr_cta >= 4.5,
                "Preset {} primary CTA contrast too low: {cr_cta:.2}",
                p.id
            );
        }
    }

    #[test]
    fn style_selector_matches_domains_and_vietnamese() {
        assert_eq!(
            select_style_preset("fintech banking wallet", "").id,
            "stripe-fintech"
        );
        assert_eq!(
            select_style_preset("iOS SwiftUI app liquid glass", "").id,
            "apple-liquid-glass"
        );
        assert_eq!(
            select_style_preset("thiết kế poster sự kiện âm nhạc", "").id,
            "poster-swiss-editorial"
        );
        assert_eq!(
            select_style_preset("ứng dụng quản lý bán hàng tiếng việt", "").id,
            "vietnamese-modern-saas"
        );
    }

    #[test]
    fn audit_catches_low_contrast_and_missing_alt() {
        let html = r#"<html><body><img src="hero.png"><p style="font-size:9px">Tiny</p></body></html>"#;
        let out = exec_audit_accessibility(
            &json!({
                "fg": "#AAAAAA",
                "bg": "#FFFFFF",
                "html": html
            }),
            ".",
        )
        .unwrap();
        assert!(out.contains("FAIL WCAG"));
        assert!(out.contains("missing `alt`"));
        assert!(out.contains("below 11px"));
        assert!(out.contains("viewport"));
    }

    #[tokio::test]
    async fn generate_design_system_writes_design_md_and_flutter_tokens() {
        let tmp = std::env::temp_dir().join(format!("hq_design_test_{}", Utc::now().timestamp_millis()));
        let res = exec_generate_design_system(
            &json!({
                "project_name": "VietPay Mobile",
                "query": "fintech banking wallet tiếng việt",
                "platform": "flutter",
                "output_dir": tmp.display().to_string(),
                "write_files": true
            }),
            ".",
        )
        .await
        .unwrap();
        assert!(res.contains("DESIGN.md"));
        assert!(tmp.join("DESIGN.md").is_file());
        assert!(tmp.join("app_design_tokens.dart").is_file());
        let dart = fs::read_to_string(tmp.join("app_design_tokens.dart")).unwrap();
        assert!(dart.contains("ThemeData lightTheme()"));
        assert!(dart.contains("Be Vietnam Pro"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn live_cdp_render_preview_and_svg_export_when_chrome_available() {
        let chrome_present = [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ]
        .iter()
        .any(|p| std::path::Path::new(p).exists());
        if !chrome_present {
            return;
        }
        let tmp = std::env::temp_dir().join(format!("hq_design_cdp_{}", Utc::now().timestamp_millis()));
        fs::create_dir_all(&tmp).unwrap();
        let http = crate::providers::build_http_client().unwrap();
        let browser = BrowserManager::new();

        // 1. Render Mobile App UI in realistic iPhone 16 Pro bezel frame
        let mobile_html = r##"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>
            body{margin:0;padding:64px 20px 32px;font-family:-apple-system,BlinkMacSystemFont,sans-serif;background:#F5F7FA;color:#101828;}
            .card{background:#FFF;border:1px solid #E4E7EC;border-radius:16px;padding:20px;box-shadow:0 4px 16px rgba(16,24,40,0.06);}
            .bal{font-size:32px;font-weight:700;font-variant-numeric:tabular-nums;margin:8px 0 16px;}
            .btn{display:block;width:100%;padding:14px;border-radius:12px;background:#1D4ED8;color:#FFF;text-align:center;font-weight:600;border:0;}
        </style></head><body><div class="card"><div style="color:#475467;font-size:14px">Tổng số dư VietPay</div><div class="bal">42.850.000 ₫</div><button class="btn">Chuyển tiền nhanh</button></div></body></html>"##;
        let out_mobile = tmp.join("vietpay_iphone.png");
        let res_mobile = exec_render_preview(
            &json!({
                "html": mobile_html,
                "preset": "iphone",
                "device_frame": true,
                "output_path": out_mobile.display().to_string(),
                "export_pdf": true
            }),
            ".",
            &http,
            &browser,
        )
        .await
        .expect("mobile render_preview");
        assert!(res_mobile.contains("[HQ_VISION_IMAGE:"));
        let png_bytes = fs::read(&out_mobile).expect("png saved");
        assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']), "valid PNG header");
        assert!(png_bytes.len() > 5_000, "non-trivial PNG render");
        assert!(out_mobile.with_extension("pdf").is_file(), "PDF exported");

        // 2. Export vector SVG Logo to multi-size PNG icons
        let svg_logo = r##"<svg viewBox="0 0 256 256"><rect width="256" height="256" rx="56" fill="#0F172A"/><path d="M64 176 L128 64 L192 176 Z" fill="#22D3EE"/></svg>"##;
        let res_svg = exec_export_svg_asset(
            &json!({
                "svg": svg_logo,
                "name": "hq_mark",
                "output_dir": tmp.display().to_string(),
                "sizes": [128, 512]
            }),
            ".",
            &http,
            &browser,
        )
        .await
        .expect("export_svg_asset");
        assert!(res_svg.contains("[HQ_VISION_IMAGE:"));
        assert!(tmp.join("hq_mark.svg").is_file());
        assert!(tmp.join("hq_mark_128x128.png").is_file());
        assert!(tmp.join("hq_mark_512x512.png").is_file());
        let _ = fs::remove_dir_all(&tmp);
    }
}

/// Shared color & typography contract exported to `reports.rs` so Word, Excel, PowerPoint,
/// and charts share the same curated palettes & Vietnamese-safe fonts as HQ Design Studio.
#[derive(Debug, Clone)]
pub(crate) struct OfficeTheme {
    pub id: String,
    pub primary: String,   // hex without '#'
    pub secondary: String, // hex without '#'
    pub accent: String,    // hex without '#'
    pub bg_light: String,  // hex without '#'
    pub surface: String,   // hex without '#'
    pub text_dark: String, // hex without '#'
    pub muted: String,     // hex without '#'
    pub border: String,    // hex without '#'
    pub cover_bg: String,  // hex without '#'
    pub font_body: String,
    pub font_heading: String,
}

fn strip_hash(hex: &str) -> String {
    hex.trim().trim_start_matches('#').to_uppercase()
}

fn first_font_name(stack: &str) -> String {
    let raw = stack.split(',').next().unwrap_or("Arial").trim();
    // Office apps reliably ship Arial/Calibri/Georgia; map CSS-only stacks safely
    match raw {
        "SF Pro Display" | "SF Pro Text" | "SF Mono" | "Geist" | "Geist Mono"
        | "Inter" | "Plus Jakarta Sans" | "Space Grotesk" | "Outfit"
        | "Lexend" | "Source Sans 3" | "DM Sans" => "Arial".to_string(),
        _ => raw.to_string(),
    }
}

pub(crate) fn resolve_office_theme(theme_id: &str) -> OfficeTheme {
    let q = theme_id.trim().to_lowercase();
    let preset = STYLE_PRESETS
        .iter()
        .find(|p| p.id == q)
        .or_else(|| {
            if q.is_empty() {
                None
            } else {
                STYLE_PRESETS
                    .iter()
                    .find(|p| p.id.contains(&q) || p.keywords.iter().any(|k| q.contains(k)))
            }
        })
        .or_else(|| STYLE_PRESETS.iter().find(|p| p.id == "corporate-executive"))
        .unwrap_or(&STYLE_PRESETS[0]);

    OfficeTheme {
        id: preset.id.to_string(),
        primary: strip_hash(preset.primary),
        secondary: strip_hash(preset.secondary),
        accent: strip_hash(preset.accent),
        bg_light: strip_hash(preset.bg_light),
        surface: strip_hash(preset.surface_light),
        text_dark: strip_hash(preset.text_light),
        muted: strip_hash(preset.muted_light),
        border: strip_hash(preset.border_light),
        cover_bg: strip_hash(preset.bg_dark),
        font_body: first_font_name(preset.body_font),
        font_heading: first_font_name(preset.display_font),
    }
}
