# Firma digital y reputación en Windows SmartScreen (Guía 2026)

Windows Defender SmartScreen y los navegadores (Edge, Chrome) marcan como *"aplicación desconocida"* o *"sospechosa"* cualquier `.exe` descargado de Internet que no esté firmado con un certificado de confianza o que todavía no haya acumulado reputación de descargas.

## Qué ya incluye Comfy Companion Plus `v3.2.0` (gratis)

- **Manifiesto de aplicación embebido (`app.manifest` / `RT_MANIFEST`)** con `requestedExecutionLevel level="asInvoker"`, compatibilidad Windows 10/11, DPI `PerMonitorV2` y `longPathAware`.
- **Compilación nativa MSVC en GitHub Actions** (`x86_64-pc-windows-msvc`) con `WebView2LoaderStatic.lib` enlazado estáticamente (un solo `.exe` portable sin DLLs sueltas).
- **Metadatos PE completos** (`RT_ICON` en 7 resoluciones, `RT_GROUP_ICON`, `RT_VERSION` estable `3.2.0`).
- **Licencia open-source MIT ([`LICENSE`](../LICENSE))**, requisito para los programas gratuitos o con descuento para proyectos abiertos.
- **Checksums SHA-256** publicados automáticamente en las notas de cada release.
- **Hook listo para Authenticode en [`.github/workflows/release.yml`](../.github/workflows/release.yml)**: si cargás los secretos `SIGN_CERT_PFX_BASE64` y `SIGN_CERT_PASSWORD` (y opcionalmente `SIGN_TIMESTAMP_URL`), CI firma y verifica el `.exe` con `signtool` antes de empaquetar el `.zip`.
- **Envío de falsos positivos a Microsoft Security Intelligence**: tras cada release se puede enviar el binario/zip en [https://www.microsoft.com/en-us/wdsi/filesubmission](https://www.microsoft.com/en-us/wdsi/filesubmission) para que Microsoft lo analice y reduzca falsos positivos en Defender.

## Opciones reales para eliminar el aviso de SmartScreen (Argentina, 2026)

| Opción | Costo | Disponible en Argentina (persona física) | Resultado en SmartScreen / Navegadores |
| --- | --- | --- | --- |
| **Microsoft Store (MSIX)** | **$0** (registro de desarrollador individual sin cargo o costo único según región) | **Sí** | **Elimina SmartScreen por completo**; Microsoft firma y distribuye el paquete. |
| **SignPath Foundation** | **$0** (plan OSS) | **Sí** | Firma Authenticode automatizada desde GitHub Actions. Exige repo público, licencia OSI (MIT ya incluida), builds reproducibles desde CI y revisión del proyecto. |
| **Certum Open Source SimplySign (Cloud)** | ~**€49–70/año** | **Sí** | Certificado OV en la nube a nombre del desarrollador individual; elimina "editor desconocido" y acumula reputación SmartScreen rápidamente. |
| **Certificado OV comercial** (DigiCert / Sectigo / SSL.com) | ~**$150–300/año** | **Sí** | Válido también para software comercial; requiere acumular reputación en las primeras descargas. |
| **Azure Artifact Signing** | — | **No** para personas físicas (solo EE. UU./Canadá en cuentas individuales) | No disponible para desarrolladores individuales en Argentina. |
| **Certificado EV comercial** | ~$350–600+/año | Sí | **Importante:** desde 2024 los certificados EV **ya no omiten SmartScreen de forma instantánea**; siguen el mismo modelo de reputación que OV. |
| **Certificado autofirmado (self-signed)** | $0 | Sí | **No sirve** para SmartScreen ni navegadores porque la cadena de confianza no es pública. |

## Recomendación práctica

1. **Si querés $0 y mantener distribución en GitHub Releases**: postulá el repositorio público a **SignPath Foundation** (ya cumple los requisitos base: MIT + build en GitHub Actions).
2. **Si querés cero fricción para usuarios finales en Windows**: publicá un paquete **MSIX en Microsoft Store** (Microsoft firma la app automáticamente).
3. **Si preferís tu propio certificado rápido para firmar directo en CI**: usá **Certum Open Source SimplySign** o un OV comercial y cargá `SIGN_CERT_PFX_BASE64` y `SIGN_CERT_PASSWORD` en *Settings → Secrets and variables → Actions*.
