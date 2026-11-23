# claunch - genera el icono del ejecutable: assets\claunch.ico y assets\claunch.res
#
#   powershell -ExecutionPolicy Bypass -File assets\icono.ps1
#
# Cheuron marfil (#F2EEE4) sobre cuadrado redondeado grafito (#141414), en 16, 24,
# 32, 48, 64 y 256 px (los pequenos como mapa de bits de 32 bits con mascara; el de
# 256, en PNG). Escribe a mano el .ico y el recurso ya compilado (.res: un RT_ICON
# por tamano y un RT_GROUP_ICON con id 1), sin rc.exe ni dependencias: build.rs
# solo tiene que pasar el .res al enlazador de MSVC. Los dos archivos se versionan
# y este script no se ejecuta al compilar: vuelve a ejecutarlo solo si cambia el
# dibujo (y comprueba despues que `cargo test` sigue en verde: una prueba revisa
# la estructura del .res).
#
# El archivo es ASCII a proposito: PowerShell 5.1 lee mal UTF-8 sin BOM.

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$Sizes = @(16, 24, 32, 48, 64, 256)
$Back = [System.Drawing.Color]::FromArgb(255, 0x14, 0x14, 0x14)
$Mark = [System.Drawing.Color]::FromArgb(255, 0xF2, 0xEE, 0xE4)

function Draw-Icon([int]$size) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::AntiAlias
    $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
    $g.Clear([System.Drawing.Color]::Transparent)

    # Cuadrado redondeado (radio del 20 %), con un margen fino desde 32 px.
    $m = [single][Math]::Floor($size / 32)
    $side = [single]($size - 2 * $m)
    $d = [single]($side * 0.4)
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.AddArc($m, $m, $d, $d, [single]180, [single]90)
    $path.AddArc([single]($m + $side - $d), $m, $d, $d, [single]270, [single]90)
    $path.AddArc([single]($m + $side - $d), [single]($m + $side - $d), $d, $d, [single]0, [single]90)
    $path.AddArc($m, [single]($m + $side - $d), $d, $d, [single]90, [single]90)
    $path.CloseFigure()
    $g.FillPath((New-Object System.Drawing.SolidBrush($Back)), $path)

    # Cheuron con los extremos cortados en horizontal, como el glifo del logo de
    # la TUI. Coordenadas en fraccion del lado: (x, y).
    $s = [single]$size
    $shape = @(@(0.30, 0.24), @(0.47, 0.24), @(0.75, 0.50), @(0.47, 0.76), @(0.30, 0.76), @(0.58, 0.50))
    $pts = New-Object 'System.Drawing.PointF[]' $shape.Count
    for ($i = 0; $i -lt $shape.Count; $i++) {
        $pts[$i] = New-Object System.Drawing.PointF([single]($shape[$i][0] * $s), [single]($shape[$i][1] * $s))
    }
    $g.FillPolygon((New-Object System.Drawing.SolidBrush($Mark)), $pts)
    $g.Dispose()
    return $bmp
}

# Pixeles en BGRA, de arriba abajo (Format32bppArgb no lleva relleno por fila).
function Get-Bgra($bmp) {
    $rect = New-Object System.Drawing.Rectangle(0, 0, $bmp.Width, $bmp.Height)
    $data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $bytes = New-Object byte[] ($data.Stride * $bmp.Height)
    [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
    $bmp.UnlockBits($data)
    return ,$bytes
}

# Imagen de icono clasica: BITMAPINFOHEADER (alto doble), colores de abajo
# arriba y mascara AND de 1 bit (1 = transparente) con filas de 4 bytes.
function Get-Dib($bmp) {
    $w = $bmp.Width
    $h = $bmp.Height
    $px = Get-Bgra $bmp
    $maskRow = [int]([Math]::Ceiling($w / 32) * 4)
    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter($ms)
    $bw.Write([int32]40)
    $bw.Write([int32]$w)
    $bw.Write([int32]($h * 2))
    $bw.Write([uint16]1)
    $bw.Write([uint16]32)
    $bw.Write([int32]0)
    $bw.Write([int32]($w * $h * 4 + $maskRow * $h))
    $bw.Write([int32]0)
    $bw.Write([int32]0)
    $bw.Write([int32]0)
    $bw.Write([int32]0)
    for ($y = $h - 1; $y -ge 0; $y--) { $bw.Write($px, $y * $w * 4, $w * 4) }
    for ($y = $h - 1; $y -ge 0; $y--) {
        $row = New-Object byte[] $maskRow
        for ($x = 0; $x -lt $w; $x++) {
            if ($px[($y * $w + $x) * 4 + 3] -eq 0) {
                $k = [int][Math]::Floor($x / 8)
                $row[$k] = [byte]($row[$k] -bor (0x80 -shr ($x % 8)))
            }
        }
        $bw.Write($row)
    }
    $bw.Flush()
    return ,$ms.ToArray()
}

function Get-Png($bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    return ,$ms.ToArray()
}

$images = @()
foreach ($size in $Sizes) {
    $bmp = Draw-Icon $size
    [byte[]]$bytes = if ($size -ge 256) { Get-Png $bmp } else { Get-Dib $bmp }
    $bmp.Dispose()
    $images += ,@($size, $bytes)
}

# ------------------------------------------------------------------ .ico
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($ms)
$bw.Write([uint16]0)
$bw.Write([uint16]1)
$bw.Write([uint16]$images.Count)
$offset = 6 + 16 * $images.Count
foreach ($img in $images) {
    $bw.Write([byte]($img[0] % 256))
    $bw.Write([byte]($img[0] % 256))
    $bw.Write([byte]0)
    $bw.Write([byte]0)
    $bw.Write([uint16]1)
    $bw.Write([uint16]32)
    $bw.Write([int32]$img[1].Length)
    $bw.Write([int32]$offset)
    $offset += $img[1].Length
}
foreach ($img in $images) { $bw.Write([byte[]]$img[1]) }
$bw.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'claunch.ico'), $ms.ToArray())

# ------------------------------------------------------------------ .res
# Formato de recursos de 32 bits: cada entrada lleva una cabecera de 32 bytes
# (tipo e id como ordinales 0xFFFF+n) y sus datos, alineados a 4 bytes. La
# primera es una entrada vacia que marca el formato.
function Write-Res($bw, [int]$type, [int]$id, [int]$flags, [int]$lang, [byte[]]$data) {
    $bw.Write([int32]$data.Length)
    $bw.Write([int32]32)
    $bw.Write([uint16]0xFFFF)
    $bw.Write([uint16]$type)
    $bw.Write([uint16]0xFFFF)
    $bw.Write([uint16]$id)
    $bw.Write([int32]0)
    $bw.Write([uint16]$flags)
    $bw.Write([uint16]$lang)
    $bw.Write([int32]0)
    $bw.Write([int32]0)
    $bw.Write($data)
    while ($bw.BaseStream.Length % 4) { $bw.Write([byte]0) }
}

$RT_ICON = 3
$RT_GROUP_ICON = 14
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($ms)
Write-Res $bw 0 0 0 0 ([byte[]]@())
for ($i = 0; $i -lt $images.Count; $i++) {
    # Movible y descartable, como los escribe rc.exe; idioma neutro.
    Write-Res $bw $RT_ICON ($i + 1) 0x1010 0 ([byte[]]$images[$i][1])
}
$gs = New-Object System.IO.MemoryStream
$gw = New-Object System.IO.BinaryWriter($gs)
$gw.Write([uint16]0)
$gw.Write([uint16]1)
$gw.Write([uint16]$images.Count)
for ($i = 0; $i -lt $images.Count; $i++) {
    $gw.Write([byte]($images[$i][0] % 256))
    $gw.Write([byte]($images[$i][0] % 256))
    $gw.Write([byte]0)
    $gw.Write([byte]0)
    $gw.Write([uint16]1)
    $gw.Write([uint16]32)
    $gw.Write([int32]$images[$i][1].Length)
    $gw.Write([uint16]($i + 1))
}
$gw.Flush()
Write-Res $bw $RT_GROUP_ICON 1 0x1030 0 $gs.ToArray()
$bw.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $PSScriptRoot 'claunch.res'), $ms.ToArray())

Write-Host "Escritos claunch.ico y claunch.res en $PSScriptRoot ($($images.Count) tamanos)."
