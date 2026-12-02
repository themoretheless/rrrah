import image.implementations.*;import utils.ImageUtils;import java.io.*;import javax.imageio.ImageIO;
public class ImageIOControls {public static void main(String[] args)throws Exception{
 GreyscaleImage a=new GreyscaleImage(new byte[]{0},1,1),b=new GreyscaleImage(new byte[]{(byte)255},1,1);
 if(args[0].equals("emplace")){SourcedImage x=new SourcedImage(a,"authored",false);x.emplaceSubimage(new SourcedImage(b,"other",false),0,0,0,0);throw new AssertionError("must terminate");}
 File target=new File(args[0],"sub/existing.png");target.getParentFile().mkdirs();ImageUtils.saveImage(a,target);int before=ImageIO.read(target).getRGB(0,0);File reported=ImageUtils.saveImage(b,target);int after=ImageIO.read(target).getRGB(0,0);
 if(before==after||reported.exists()||reported.getCanonicalPath().equals(target.getCanonicalPath()))throw new AssertionError();
 System.out.println("existing_target_overwritten=true; returned_path_exists=false; returned_path_is_requested_target=false");
}}