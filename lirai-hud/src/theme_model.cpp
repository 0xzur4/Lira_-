#include "theme_model.h"

#include <algorithm>
#include <cmath>

namespace lirai {

ThemeModel::ThemeModel(QObject *parent)
    : QObject(parent) {
    wcagRatio_ = computeWcagContrast(textPrimary_, surface_);
}

QColor ThemeModel::surfaceGlass() const noexcept {
    QColor glass = surface_;
    glass.setAlphaF(static_cast<float>(std::clamp(surfaceAlpha_, 0.25, 0.98)));
    return glass;
}

void ThemeModel::applyTokensJson(const QJsonObject &tokens) {
    if (tokens.isEmpty()) {
        return;
    }

    const bool oldBlurEnabled = blurEnabled();

    surface_ = parseColorField(tokens, QStringLiteral("surface"), QStringLiteral("surface"), surface_);
    surfaceAlpha_ = std::clamp(
        parseDoubleField(tokens, QStringLiteral("surfaceAlpha"), QStringLiteral("surface_alpha"), surfaceAlpha_),
        0.25,
        0.98
    );
    accent_ = parseColorField(tokens, QStringLiteral("accent"), QStringLiteral("accent"), accent_);
    accentSoft_ = parseColorField(tokens, QStringLiteral("accentSoft"), QStringLiteral("accent_soft"), accentSoft_);

    const QColor rawTextPrimary = parseColorField(
        tokens, QStringLiteral("textPrimary"), QStringLiteral("text_primary"), textPrimary_);
    const QColor rawTextSecondary = parseColorField(
        tokens, QStringLiteral("textSecondary"), QStringLiteral("text_secondary"), textSecondary_);

    // Guard WCAG AA (>= 4.5:1) so AI-generated themes can never produce unreadable HUD text.
    textPrimary_ = enforceWcagContrast(rawTextPrimary, surface_);
    textSecondary_ = enforceWcagContrast(rawTextSecondary, surface_);

    border_ = parseColorField(tokens, QStringLiteral("border"), QStringLiteral("border"), border_);
    danger_ = parseColorField(tokens, QStringLiteral("danger"), QStringLiteral("danger"), danger_);
    success_ = parseColorField(tokens, QStringLiteral("success"), QStringLiteral("success"), success_);
    warning_ = parseColorField(tokens, QStringLiteral("warning"), QStringLiteral("warning"), warning_);

    blurRadius_ = std::clamp(
        parseIntField(tokens, QStringLiteral("blurRadius"), QStringLiteral("blur_radius"), blurRadius_),
        0,
        64
    );
    cornerRadius_ = std::clamp(
        parseIntField(tokens, QStringLiteral("cornerRadius"), QStringLiteral("corner_radius"), cornerRadius_),
        0,
        28
    );

    if (tokens.contains(QStringLiteral("name")) && tokens.value(QStringLiteral("name")).isString()) {
        themeName_ = tokens.value(QStringLiteral("name")).toString();
    } else if (tokens.contains(QStringLiteral("themeName")) && tokens.value(QStringLiteral("themeName")).isString()) {
        themeName_ = tokens.value(QStringLiteral("themeName")).toString();
    } else if (tokens.contains(QStringLiteral("theme_name")) && tokens.value(QStringLiteral("theme_name")).isString()) {
        themeName_ = tokens.value(QStringLiteral("theme_name")).toString();
    }

    const qreal computedRatio = computeWcagContrast(textPrimary_, surface_);
    const qreal reportedRatio = parseDoubleField(
        tokens,
        QStringLiteral("wcagRatio"),
        QStringLiteral("wcag_min_ratio"),
        parseDoubleField(tokens, QStringLiteral("wcagRatio"), QStringLiteral("wcag_ratio"), computedRatio)
    );
    wcagRatio_ = std::max(computedRatio, std::min(reportedRatio, 21.0));

    emit themeChanged();
    if (blurEnabled() != oldBlurEnabled) {
        emit blurEnabledChanged();
    }
}

void ThemeModel::setCreatorYieldBlurSuspended(bool suspended) {
    if (creatorYieldSuspended_ == suspended) {
        return;
    }
    const bool oldBlurEnabled = blurEnabled();
    creatorYieldSuspended_ = suspended;
    emit themeChanged();
    if (blurEnabled() != oldBlurEnabled) {
        emit blurEnabledChanged();
    }
}

void ThemeModel::resetDefaultTheme() {
    const bool oldBlurEnabled = blurEnabled();
    surface_ = QColor(QStringLiteral("#121722"));
    surfaceAlpha_ = 0.78;
    accent_ = QColor(QStringLiteral("#38BDF8"));
    accentSoft_ = QColor(QStringLiteral("#1D3552"));
    textPrimary_ = QColor(QStringLiteral("#F8FAFC"));
    textSecondary_ = QColor(QStringLiteral("#A5B4C8"));
    border_ = QColor(QStringLiteral("#334155"));
    danger_ = QColor(QStringLiteral("#F43F5E"));
    success_ = QColor(QStringLiteral("#34D399"));
    warning_ = QColor(QStringLiteral("#FBBF24"));
    blurRadius_ = 24;
    cornerRadius_ = 14;
    themeName_ = QStringLiteral("Lirai Aurora");
    wcagRatio_ = computeWcagContrast(textPrimary_, surface_);

    emit themeChanged();
    if (blurEnabled() != oldBlurEnabled) {
        emit blurEnabledChanged();
    }
}

qreal ThemeModel::relativeLuminance(const QColor &color) noexcept {
    const auto linearize = [](qreal channel) noexcept -> qreal {
        return (channel <= 0.03928) ? (channel / 12.92) : std::pow((channel + 0.055) / 1.055, 2.4);
    };
    const qreal r = linearize(static_cast<qreal>(color.redF()));
    const qreal g = linearize(static_cast<qreal>(color.greenF()));
    const qreal b = linearize(static_cast<qreal>(color.blueF()));
    return (0.2126 * r) + (0.7152 * g) + (0.0722 * b);
}

qreal ThemeModel::computeWcagContrast(const QColor &foreground, const QColor &background) noexcept {
    const qreal l1 = relativeLuminance(foreground);
    const qreal l2 = relativeLuminance(background);
    const qreal lighter = std::max(l1, l2);
    const qreal darker = std::min(l1, l2);
    return (lighter + 0.05) / (darker + 0.05);
}

QColor ThemeModel::enforceWcagContrast(const QColor &textCandidate, const QColor &bgSurface) noexcept {
    if (computeWcagContrast(textCandidate, bgSurface) >= kWcagMinimumAa) {
        return textCandidate;
    }
    const QColor highContrastLight(QStringLiteral("#F8FAFC"));
    const QColor highContrastDark(QStringLiteral("#0F172A"));
    return (computeWcagContrast(highContrastLight, bgSurface) >= computeWcagContrast(highContrastDark, bgSurface))
        ? highContrastLight
        : highContrastDark;
}

QColor ThemeModel::parseColorField(const QJsonObject &obj,
                                   const QString &camelKey,
                                   const QString &snakeKey,
                                   const QColor &fallback) {
    QString raw;
    if (obj.contains(camelKey) && obj.value(camelKey).isString()) {
        raw = obj.value(camelKey).toString();
    } else if (obj.contains(snakeKey) && obj.value(snakeKey).isString()) {
        raw = obj.value(snakeKey).toString();
    } else {
        return fallback;
    }

    const QColor parsed = QColor::fromString(raw);
    return parsed.isValid() ? parsed : fallback;
}

qreal ThemeModel::parseDoubleField(const QJsonObject &obj,
                                   const QString &camelKey,
                                   const QString &snakeKey,
                                   qreal fallback) {
    if (obj.contains(camelKey) && obj.value(camelKey).isDouble()) {
        return obj.value(camelKey).toDouble(fallback);
    }
    if (obj.contains(snakeKey) && obj.value(snakeKey).isDouble()) {
        return obj.value(snakeKey).toDouble(fallback);
    }
    return fallback;
}

int ThemeModel::parseIntField(const QJsonObject &obj,
                              const QString &camelKey,
                              const QString &snakeKey,
                              int fallback) {
    if (obj.contains(camelKey) && obj.value(camelKey).isDouble()) {
        return obj.value(camelKey).toInt(fallback);
    }
    if (obj.contains(snakeKey) && obj.value(snakeKey).isDouble()) {
        return obj.value(snakeKey).toInt(fallback);
    }
    return fallback;
}

} // namespace lirai
