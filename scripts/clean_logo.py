import os
from PIL import Image

def clean_logo():
    input_path = "assets/logo.png"
    if not os.path.exists(input_path):
        print(f"Error: {input_path} not found.")
        return

    # Load image and convert to RGBA
    img = Image.open(input_path).convert("RGBA")
    width, height = img.size
    pixels = img.load()

    # 1. Sample unique background colors at the corners
    corners = [(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)]
    bg_colors = set()
    for cx, cy in corners:
        r, g, b, a = pixels[cx, cy]
        bg_colors.add((r, g, b))

    print(f"Detected background RGB swatches: {bg_colors}")

    # 2. Iterate and apply transparency threshold masking
    threshold = 15 # tolerance for compression artifacts
    for y in range(height):
        for x in range(width):
            r, g, b, a = pixels[x, y]
            
            # Compare current pixel against all detected background colors
            is_bg = False
            for bg in bg_colors:
                if (abs(r - bg[0]) <= threshold and 
                    abs(g - bg[1]) <= threshold and 
                    abs(b - bg[2]) <= threshold):
                    is_bg = True
                    break
            
            if is_bg:
                pixels[x, y] = (0, 0, 0, 0) # Set to fully transparent

    # Save cleaned image
    img.save(input_path, "PNG")
    print(f"Successfully cleaned fake transparent background and overwrote {input_path}!")

if __name__ == "__main__":
    clean_logo()
