// Single source of truth for the mmmux documentation site's logical-document model.

export const SITE_ORIGIN_ENV = "MMMUX_SITE_ORIGIN";
export const DEFAULT_ORIGIN = "https://mmmux.com";

export const DEFAULT_LOCALE = "en";
export const LOCALES = ["en", "zh-CN"];
export const LOCALE_NAMES = { en: "English", "zh-CN": "简体中文" };

// Logical document catalog order — concise, zero-repetition 8-doc structure.
export const DOC_ORDER = [
  "quick-start",
  "architecture",
  "self-hosting",
  "clients",
  "extension",
  "cli-reference",
  "security-and-privacy",
  "migration-and-troubleshooting",
];

export const MAINTAINER_DOCS = [];

export const READING_ORDER = DOC_ORDER.filter((slug) => !MAINTAINER_DOCS.includes(slug));

export const NAV_GROUPS = [
  { slugs: ["quick-start", "architecture", "self-hosting"] },
  { slugs: ["clients", "extension", "cli-reference"] },
  { slugs: ["security-and-privacy", "migration-and-troubleshooting"] },
];

export const REDIRECTS = {
  "mmmux-v2-guide": "architecture",
  "overview": "architecture",
  "install": "quick-start",
  "agent-install": "quick-start",
  "cloudflare-edge-deployment": "self-hosting",
  "existing-worker-connect": "self-hosting",
  "chatgpt-connector": "clients",
  "privacy": "security-and-privacy",
  "troubleshooting": "migration-and-troubleshooting",
};

export const NAV_GROUP_LABELS = {
  en: ["Start", "Clients & Extension", "Security & Operations"],
  "zh-CN": ["开始", "客户端与扩展", "安全与运维"],
};

export const UI = {
  en: {
    htmlLang: "en",
    docsNav: "Docs",
    brandHomeAria: "mmmux home",
    langSwitcherAria: "Change language",
    searchTriggerAria: "Open search",
    searchLabel: "Search",
    searchCloseAria: "Close search",
    searchEyebrow: "Documentation",
    searchTitle: "Search mmmux docs",
    searchPlaceholder: "Search guides, commands, and sections…",
    searchHint: "Type to search across all guides (supports English and Chinese queries).",
    searchNoResults: "No results for “%s”.",
    openNav: "Open documentation navigation",
    closeNav: "Close documentation navigation",
    themeToggleAria: "Toggle color theme",
    themeToLight: "Switch to light theme",
    themeToDark: "Switch to dark theme",
    docsSidebarAria: "Documentation",
    onThisPage: "On this page",
    tocEmpty: "No sections",
    previous: "Previous",
    next: "Next",
    pageNavAria: "Adjacent documentation pages",
    docsIndex: "Documentation index",
    editSource: "Edit on GitHub",
    indexEyebrow: "mmmux v2.0 Documentation",
    indexTitle: "Every AI you already use, securely connected to every machine you own",
    indexLead:
      "MM MUX converges N AI entries × M heterogeneous machines and kernels (hc → rex → tmux → mm-native) into one zero-trust control and supervision narrow waist.",
    catalogEyebrow: "Directory",
    catalogTitle: "Browse guides by topic",
    catalogLead: "Use the sidebar or ⌘K search from any page, or jump directly into a track below.",
    indexCtaStart: "Quick Start",
    indexCtaArch: "Architecture",
    indexCtaSelfHost: "Self-Hosting",
    versionBadgeAria: "Source version",
    redirectFollow: "This page has moved; continue to the new address →",
    copyCode: "Copy",
    copiedCode: "Copied",
  },
  "zh-CN": {
    htmlLang: "zh-CN",
    docsNav: "文档",
    brandHomeAria: "mmmux 首页",
    langSwitcherAria: "切换语言",
    searchTriggerAria: "打开搜索",
    searchLabel: "搜索",
    searchCloseAria: "关闭搜索",
    searchEyebrow: "文档",
    searchTitle: "搜索 mmmux 文档",
    searchPlaceholder: "搜索指南、命令或章节…",
    searchHint: "输入关键词搜索全部文档（支持中 / 英双语检索）。",
    searchNoResults: "未找到“%s”的相关结果。",
    openNav: "打开文档导航",
    closeNav: "关闭文档导航",
    themeToggleAria: "切换颜色主题",
    themeToLight: "切换到浅色主题",
    themeToDark: "切换到深色主题",
    docsSidebarAria: "文档导航",
    onThisPage: "本页目录",
    tocEmpty: "无章节",
    previous: "上一篇",
    next: "下一篇",
    pageNavAria: "相邻文档页面",
    docsIndex: "文档索引",
    editSource: "在 GitHub 编辑此页",
    indexEyebrow: "mmmux v2.0 文档中心",
    indexTitle: "你已有的每一个 AI，安全连上你的每一台电脑",
    indexLead:
      "MM MUX 将 N 类 AI 入口 × M 台异构机器与内核（hc → rex → tmux → mm-native）收敛为一条零信任控制与监工窄腰。",
    catalogEyebrow: "分类目录",
    catalogTitle: "按主题浏览指南",
    catalogLead: "随时使用左侧导航或 ⌘K 搜索，或从下方直接进入对应章节。",
    indexCtaStart: "快速开始",
    indexCtaArch: "系统架构",
    indexCtaSelfHost: "自托管部署",
    versionBadgeAria: "源码版本",
    redirectFollow: "此页面已迁移，请前往新地址继续阅读 →",
    copyCode: "复制",
    copiedCode: "已复制",
  },
};
