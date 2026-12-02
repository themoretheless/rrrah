import image.implementations.*;import java.util.*;
public class PixelBoundaryControls {public static void main(String[] args){
 List<String> failed=new ArrayList<>();int passed=0;for(int w=1;w<=4;w++)for(int h=1;h<=4;h++){byte[] pixels=new byte[w*h];Arrays.fill(pixels,(byte)200);try{GreyscaleImage out=new GreyscaleImage(pixels,w,h).resizeBilinear(7,5);for(byte v:out.getPixels())if((v&255)<199||(v&255)>200)throw new AssertionError("constant changed");passed++;}catch(ArrayIndexOutOfBoundsException e){failed.add(w+"x"+h);}}
 GreyscaleImage gray=new GreyscaleImage(new byte[]{(byte)200},1,1);if(gray.getPixel(0)!=-56||gray.getPixel(0,0)!=200)throw new AssertionError();if(!failed.contains("2x1"))throw new AssertionError("boundary not reproduced");
 System.out.println("constant_resize_pass="+passed+"; array_bounds_failures="+failed+"; getPixel_index=-56; getPixel_xy=200");
}}