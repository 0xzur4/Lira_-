#pragma once

#include <QColor>
#include <QJsonObject>
#include <QObject>
#include <QString>

namespace lirai {

/**
 * Live ThemeTokens model synchronized atomically from lirai-core theme_engine.rs.
 * Drives < 200 ms animated glass/color transitions across all HUD Wayland surfaces
 * while strictly preserving WCAG 2.1 AA (>= 4.5:1) text contrast.
 */
class ThemeModel final : public QObject {
    Q_OBJECT

    Q_PROPERTY(QColor surface READ surface NOTIFY themeChanged)
    Q_PROPERTY(qreal surfaceAlpha READ surfaceAlpha NOTIFY themeChanged)
    Q_PROPERTY(QColor surfaceGlass READ surfaceGlass NOTIFY themeChanged)
    Q_PROPERTY(QColor accent READ accent NOTIFY themeChanged)
    Q_PROPERTY(QColor accentSoft READ accentSoft NOTIFY themeChanged)
    Q_PROPERTY(QColor textPrimary READ textPrimary NOTIFY themeChanged)
    Q_PROPERTY(QColor textSecondary READ textSecondary NOTIFY themeChanged)
    Q_PROPERTY(QColor border READ border NOTIFY themeChanged)
    Q_PROPERTY(QColor danger READ danger NOTIFY themeChanged)
    Q_PROPERTY(QColor success READ success NOTIFY themeChanged)
    Q_PROPERTY(QColor warning READ warning NOTIFY themeChanged)
    Q_PROPERTY(int blurRadius READ blurRadius NOTIFY themeChanged)
    Q_PROPERTY(int cornerRadius READ cornerRadius NOTIFY themeChanged)
    Q_PROPERTY(qreal wcagRatio READ wcagRatio NOTIFY themeChanged)
    Q_PROPERTY(QString themeName READ themeName NOTIFY themeChanged)
    Q_PROPERTY(int transitionMs READ transitionMs CONSTANT)
    Q_PROPERTY(bool blurEnabled READ blurEnabled NOTIFY blurEnabledChanged)

public:
    explicit ThemeModel(QObject *parent = nullptr);

    [[nodiscard]] QColor surface() const noexcept { return surface_; }
    [[nodiscard]] qreal surfaceAlpha() const noexcept { return surfaceAlpha_; }
    [[nodiscard]] QColor surfaceGlass() const noexcept;
    [[nodiscard]] QColor accent() const noexcept { return accent_; }
    [[nodiscard]] QColor accentSoft() const noexcept { return accentSoft_; }
    [[nodiscard]] QColor textPrimary() const noexcept { return textPrimary_; }
    [[nodiscard]] QColor textSecondary() const noexcept { return textSecondary_; }
    [[nodiscard]] QColor border() const noexcept { return border_; }
    [[nodiscard]] QColor danger() const noexcept { return danger_; }
    [[nodiscard]] QColor success() const noexcept { return success_; }
    [[nodiscard]] QColor warning() const noexcept { return warning_; }
    [[nodiscard]] int blurRadius() const noexcept { return creatorYieldSuspended_ ? 0 : blurRadius_; }
    [[nodiscard]] int cornerRadius() const noexcept { return cornerRadius_; }
    [[nodiscard]] qreal wcagRatio() const noexcept { return wcagRatio_; }
    [[nodiscard]] QString themeName() const noexcept { return themeName_; }
    [[nodiscard]] int transitionMs() const noexcept { return kTransitionMs; }
    [[nodiscard]] bool blurEnabled() const noexcept { return !creatorYieldSuspended_ && blurRadius_ > 0; }

    void applyTokensJson(const QJsonObject &tokens);
    void setCreatorYieldBlurSuspended(bool suspended);
    Q_INVOKABLE void resetDefaultTheme();

    [[nodiscard]] static qreal computeWcagContrast(const QColor &foreground, const QColor &background) noexcept;

signals:
    void themeChanged();
    void blurEnabledChanged();

private:
    static constexpr int kTransitionMs = 180; // Atomic transition strictly < 200 ms
    static constexpr qreal kWcagMinimumAa = 4.5;

    [[nodiscard]] static qreal relativeLuminance(const QColor &color) noexcept;
    [[nodiscard]] static QColor parseColorField(const QJsonObject &obj,
                                                const QString &camelKey,
                                                const QString &snakeKey,
                                                const QColor &fallback);
    [[nodiscard]] static qreal parseDoubleField(const QJsonObject &obj,
                                                const QString &camelKey,
                                                const QString &snakeKey,
                                                qreal fallback);
    [[nodiscard]] static int parseIntField(const QJsonObject &obj,
                                           const QString &camelKey,
                                           const QString &snakeKey,
                                           int fallback);
    [[nodiscard]] static QColor enforceWcagContrast(const QColor &textCandidate,
                                                    const QColor &bgSurface) noexcept;

    QColor surface_{QStringLiteral("#121722")};
    qreal surfaceAlpha_{0.78};
    QColor accent_{QStringLiteral("#38BDF8")};
    QColor accentSoft_{QStringLiteral("#1D3552")};
    QColor textPrimary_{QStringLiteral("#F8FAFC")};
    QColor textSecondary_{QStringLiteral("#A5B4C8")};
    QColor border_{QStringLiteral("#334155")};
    QColor danger_{QStringLiteral("#F43F5E")};
    QColor success_{QStringLiteral("#34D399")};
    QColor warning_{QStringLiteral("#FBBF24")};
    int blurRadius_{24};
    int cornerRadius_{14};
    qreal wcagRatio_{15.1};
    QString themeName_{QStringLiteral("Lirai Aurora")};
    bool creatorYieldSuspended_{false};
};

} // namespace lirai
